import Darwin
import Foundation

struct Invalid: Error, CustomStringConvertible {
    let description: String
    init(_ reason: String) { description = reason }
}

// Only the trusted Host supplies these paths, after materialization and grant checks.
struct Options {
    let kernel, initrd, store: URL
    let image: String
    let rpc: Int32
    let idleMs, cpus, memoryMiB: Int
    let domainLock: FileHandle

    init(_ arguments: [String]) throws {
        var values = [String: String]()
        var args = arguments.makeIterator()
        while let key = args.next() {
            guard let value = args.next(), values[key] == nil else { throw Invalid("invalid arguments") }
            values[key] = value
        }

        func take(_ key: String) throws -> String {
            guard let value = values.removeValue(forKey: key) else { throw Invalid("missing \(key)") }
            return value
        }
        func number(_ key: String, _ range: ClosedRange<Int>, _ fallback: Int) throws -> Int {
            let raw = values.removeValue(forKey: key) ?? String(fallback)
            guard let value = Int(raw), range.contains(value) else { throw Invalid("invalid \(key)") }
            return value
        }
        func path(_ key: String, directory: Bool = false) throws -> URL {
            let raw = try take(key)
            let url = URL(fileURLWithPath: raw)
            var info = stat()
            // Foundation can abbreviate /private/var to /var on Darwin.
            guard raw.hasPrefix("/"), let resolved = realpath(raw, nil) else {
                throw Invalid("invalid \(key)")
            }
            defer { free(resolved) }
            guard String(cString: resolved).utf8.elementsEqual(raw.utf8),
                  lstat(raw, &info) == 0,
                  (info.st_mode & S_IFMT) == (directory ? S_IFDIR : S_IFREG)
            else { throw Invalid("invalid \(key)") }
            return url
        }

        kernel = try path("--kernel")
        initrd = try path("--initrd")
        store = try path("--store", directory: true)
        image = try take("--image")
        // Only expose the authenticated archive to the read-only virtiofs share.
        let contents = try FileManager.default.contentsOfDirectory(atPath: store.path)
        let archive = store.appendingPathComponent("store.tar").path
        var item = stat()
        guard contents == ["store.tar"], lstat(archive, &item) == 0,
              item.st_mode & S_IFMT == S_IFREG, item.st_nlink == 1,
              item.st_uid == geteuid(), item.st_mode & 0o7777 == 0o400, item.st_size > 0,
              lstat(store.path, &item) == 0, item.st_uid == geteuid(), item.st_mode & 0o7777 == 0o700
        else { throw Invalid("expected private read-only store.tar") }
        guard image.utf8.count <= 512,
              image.range(of: #"\A[a-z0-9][a-z0-9._:/-]*/[a-z0-9._/-]+@sha256:[0-9a-f]{64}\z"#,
                          options: .regularExpression) != nil
        else { throw Invalid("expected a pinned image") }

        cpus = try number("--cpus", 1...2, 2)
        memoryMiB = try number("--memory-mib", 256...6144, 6144)
        idleMs = try number("--idle-ms", 100...3600000, 30000)
        rpc = Int32(try number("--rpc-fd", 3...Int(Int32.max), 3))
        var peer = sockaddr_un()
        var size = socklen_t(MemoryLayout.size(ofValue: peer))
        var type: Int32 = 0
        var typeSize = socklen_t(MemoryLayout.size(ofValue: type))
        let fd = rpc
        let connected = withUnsafeMutablePointer(to: &peer) {
            $0.withMemoryRebound(to: sockaddr.self, capacity: 1) { getpeername(fd, $0, &size) }
        }
        guard connected == 0, peer.sun_family == AF_UNIX,
              getsockopt(fd, SOL_SOCKET, SO_TYPE, &type, &typeSize) == 0, type == SOCK_STREAM,
              fcntl(fd, F_GETFL) & O_NONBLOCK == 0
        else { throw Invalid("expected inherited blocking Unix stream") }

        let domain = try take("--domain")
        let state = try path("--state", directory: true)
        var info = stat()
        guard values.isEmpty, domain.range(of: #"\A[0-9a-f]{64}\z"#, options: .regularExpression) != nil,
              lstat(state.path, &info) == 0, info.st_uid == geteuid(), info.st_mode & 0o077 == 0
        else { throw Invalid("invalid domain, private state directory or unknown option") }
        // Never unlink the inode. Parallel launchers must contend on the same lock.
        let lock = open(state.appendingPathComponent(domain + ".lock").path,
                        O_RDWR | O_CREAT | O_NOFOLLOW | O_CLOEXEC | O_NONBLOCK, 0o600)
        guard lock >= 0 else { throw Invalid("cannot open domain lock") }
        domainLock = FileHandle(fileDescriptor: lock, closeOnDealloc: true)
        guard fstat(lock, &info) == 0, info.st_mode & S_IFMT == S_IFREG,
              info.st_uid == geteuid(), info.st_nlink == 1, info.st_mode & 0o077 == 0,
              flock(lock, LOCK_EX | LOCK_NB) == 0 else { throw Invalid("domain unavailable") }
    }
}
