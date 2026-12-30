import Darwin
import Foundation
import Virtualization

// Only the two blocking stream pumps run outside the main queue. Keep both
// descriptors alive for the lifetime of this single-VM launcher.
private func pump(_ source: Int32, _ target: Int32) {
    var buffer = [UInt8](repeating: 0, count: 65536)
    while true {
        let n = buffer.withUnsafeMutableBytes { read(source, $0.baseAddress, $0.count) }
        if n < 0 && errno == EINTR { continue }
        if n <= 0 { return }
        var offset = 0
        while offset < n {
            let written = buffer.withUnsafeBytes {
                write(target, $0.baseAddress!.advanced(by: offset), n - offset)
            }
            if written < 0 && errno == EINTR { continue }
            if written <= 0 { return }
            offset += written
        }
    }
}

final class Session: NSObject, VZVirtualMachineDelegate {
    private enum Phase { case starting, connected, ready, busy, idle, draining, forcing }
    private var phase = Phase.starting
    private let vm: VZVirtualMachine
    private let options: Options
    private var connection: VZVirtioSocketConnection?
    private var signals = [DispatchSourceSignal]()
    private var timer: DispatchSourceTimer?
    private var expectedStop = false

    init(_ vm: VZVirtualMachine, _ options: Options) {
        self.vm = vm
        self.options = options
        super.init()
        vm.delegate = self
    }

    private func deadline(_ ms: Int, _ action: @escaping () -> Void) {
        timer?.cancel()
        let next = DispatchSource.makeTimerSource(queue: .main)
        next.schedule(deadline: .now() + .milliseconds(ms))
        next.setEventHandler(handler: action)
        timer = next
        next.resume()
    }

    // Loss of the event reader must still allow PID 1 to drain the guest.
    private func notify(_ name: String) {
        if !event(name) { drain("events_lost") }
    }

    func start() {
        for sig in [SIGTERM, SIGINT, SIGHUP] {
            signal(sig, SIG_IGN)
            let source = DispatchSource.makeSignalSource(signal: sig, queue: .main)
            source.setEventHandler { self.drain("signal") }
            signals.append(source)
            source.resume()
        }
        let input = DispatchSource.makeReadSource(fileDescriptor: STDIN_FILENO, queue: .main)
        input.setEventHandler {
            var byte: UInt8 = 0
            let count = read(STDIN_FILENO, &byte, 1)
            if count == 1 {
                self.command(byte)
            } else if count == 0 || errno != EINTR {
                input.cancel()
                self.drain("control_lost")
            }
        }
        input.resume()

        deadline(10000) { self.force("startup_timeout") }
        guard event("starting") else { exit(1) }
        vm.start { result in
            switch result {
            case .success:
                if self.phase == .forcing { self.stopVM(); return }
                self.notify("started")
                self.connect()
            case .failure(let error):
                event("start_failed", error.localizedDescription)
                exit(1)
            }
        }
    }

    private func connect() {
        guard phase == .starting else { return }
        guard let device = vm.socketDevices.first as? VZVirtioSocketDevice else {
            force("no_vsock")
            return
        }
        device.connect(toPort: 1024) { result in
            guard self.phase == .starting else { return }
            switch result {
            case .failure:
                DispatchQueue.main.asyncAfter(deadline: .now() + .milliseconds(20)) { self.connect() }
            case .success(let connection):
                self.connection = connection
                self.phase = .connected
                self.notify("connected")
                let guest = connection.fileDescriptor
                let host = self.options.rpc
                for (from, to, reason) in [(guest, host, "guest_stream_lost"), (host, guest, "rpc_lost")] {
                    DispatchQueue.global().async {
                        pump(from, to)
                        DispatchQueue.main.async { self.drain(reason) }
                    }
                }
            }
        }
    }

    private func command(_ byte: UInt8) {
        if byte == 70 { force("requested"); return } // F
        if phase == .forcing || phase == .draining { return }
        switch (phase, byte) {
        case (.connected, 82), (.busy, 73): // R after image validation, I after final wait
            phase = byte == 82 ? .ready : .idle
            deadline(options.idleMs) { self.drain("idle", expected: true) }
            notify(byte == 82 ? "ready" : "idle")
        case (.ready, 66): // B before dispatch
            timer?.cancel()
            phase = .busy
            notify("busy")
        case (_, 81): // Q
            drain("requested", expected: phase == .idle || phase == .ready)
        default:
            drain("invalid_transition")
        }
    }

    private func drain(_ reason: String, expected: Bool = false) {
        guard phase != .draining && phase != .forcing else { return }
        guard let connection else { force(reason); return }
        phase = .draining
        expectedStop = expected
        // Deliver EOF to the supervisor before waiting for its cleanup and poweroff.
        shutdown(connection.fileDescriptor, SHUT_WR)
        shutdown(options.rpc, SHUT_RDWR)
        deadline(12000) { self.force("drain_timeout") }
        if !event("draining", reason) { expectedStop = false }
    }

    private func force(_ reason: String) {
        guard phase != .forcing else { return }
        phase = .forcing
        expectedStop = false
        deadline(5000) { event("failed", "stop_timeout"); exit(1) }
        event("forcing", reason)
        if vm.state != .starting { stopVM() }
    }

    private func stopVM() {
        guard vm.canStop else { event("failed", "cannot_stop"); exit(1) }
        vm.stop { error in
            event("failed", error == nil ? "forced" : "stop_error")
            exit(1)
        }
    }

    func guestDidStop(_ virtualMachine: VZVirtualMachine) {
        guard event("stopped", expectedStop ? "guest" : "unexpected") else { exit(1) }
        exit(expectedStop ? 0 : 1)
    }

    func virtualMachine(_ virtualMachine: VZVirtualMachine, didStopWithError error: Error) {
        event("failed", error.localizedDescription)
        exit(1)
    }
}
