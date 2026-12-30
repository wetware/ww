import Darwin
import Foundation
import Security
import Virtualization

private let started = DispatchTime.now()
@discardableResult
func event(_ name: String, _ reason: String = "") -> Bool {
    let ms = Double(DispatchTime.now().uptimeNanoseconds - started.uptimeNanoseconds) / 1e6
    let fields: [String: Any] = ["event": name, "reason": reason, "ms": ms]
    guard var data = try? JSONSerialization.data(withJSONObject: fields) else { exit(1) }
    data.append(10)
    // A Host that no longer reads events must not stall VM teardown.
    let count = data.withUnsafeBytes { write(STDOUT_FILENO, $0.baseAddress, $0.count) }
    return count == data.count
}

// This reports local prerequisites only. The Host authenticates this binary
// before execution and separately verifies the selected boot set and image.
func checkPlatform() throws {
    guard let task = SecTaskCreateFromSelf(nil),
          let value = SecTaskCopyValueForEntitlement(task, "com.apple.security.virtualization" as CFString, nil),
          CFGetTypeID(value) == CFBooleanGetTypeID(), value as? Bool == true
    else { throw Invalid("missing virtualization entitlement") }
    guard VZVirtualMachine.isSupported else { throw Invalid("virtualization unavailable") }
}

func machine(_ options: Options) throws -> VZVirtualMachine {
    let config = VZVirtualMachineConfiguration()
    config.cpuCount = options.cpus
    config.memorySize = UInt64(options.memoryMiB) << 20
    config.entropyDevices = [VZVirtioEntropyDeviceConfiguration()]
    config.socketDevices = [VZVirtioSocketDeviceConfiguration()]
    let serial = VZVirtioConsoleDeviceSerialPortConfiguration()
    serial.attachment = VZFileHandleSerialPortAttachment(
        fileHandleForReading: nil, fileHandleForWriting: .standardError)
    config.serialPorts = [serial]
    let share = VZVirtioFileSystemDeviceConfiguration(tag: "store")
    share.share = VZSingleDirectoryShare(directory: VZSharedDirectory(url: options.store, readOnly: true))
    config.directorySharingDevices = [share]
    let boot = VZLinuxBootLoader(kernelURL: options.kernel)
    boot.initialRamdiskURL = options.initrd
    let epoch = Int(Date().timeIntervalSince1970)
    boot.commandLine = "console=hvc0 panic=0 quiet rcupdate.rcu_expedited=1 " +
                       "ww.image=\(options.image) ww.epoch=\(epoch)"
    config.bootLoader = boot
    try config.validate()
    return VZVirtualMachine(configuration: config)
}

signal(SIGPIPE, SIG_IGN)
_ = fcntl(STDOUT_FILENO, F_SETFL, fcntl(STDOUT_FILENO, F_GETFL) | O_NONBLOCK)
do {
    try checkPlatform()
    let arguments = Array(CommandLine.arguments.dropFirst())
    if arguments == ["--doctor"] {
        exit(event("supported") ? 0 : 1)
    }
    let options = try Options(arguments)
    let session = Session(try machine(options), options)
    withExtendedLifetime(session) {
        session.start()
        RunLoop.main.run()
    }
    exit(1)
} catch {
    event("rejected", String(describing: error))
    exit(2)
}
