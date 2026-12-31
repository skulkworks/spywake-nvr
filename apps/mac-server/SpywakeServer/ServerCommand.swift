import Foundation

enum ServerCommand {
    struct Failure: LocalizedError {
        let message: String
        var errorDescription: String? { message }
    }

    static func run(_ executable: URL, _ arguments: [String]) async throws -> Data {
        try await withCheckedThrowingContinuation { continuation in
            DispatchQueue.global(qos: .utility).async {
                continuation.resume(with: Result { try read(executable, arguments) })
            }
        }
    }

    /// Whether a program of the system did what was asked, however long it takes.
    static func succeeds(_ executable: URL, _ arguments: [String]) async -> Bool {
        await withCheckedContinuation { continuation in
            DispatchQueue.global(qos: .utility).async {
                let process = Process()
                process.executableURL = executable
                process.arguments = arguments
                process.standardOutput = FileHandle.nullDevice
                process.standardError = FileHandle.nullDevice
                guard (try? process.run()) != nil else { return continuation.resume(returning: false) }
                process.waitUntilExit()
                continuation.resume(returning: process.terminationStatus == 0)
            }
        }
    }

    /// The web client at `origin`, signed in. `name` asks for the server's spywake.me address, which `origin` then is.
    static func webURL(_ executable: URL, directory: URL, origin: URL, name: Bool = false) async -> URL {
        let arguments = ["--data-dir", directory.path, "sign-in-link"] + (name ? ["--name"] : [])
        guard let linkOutput = try? await run(executable, arguments),
              let text = String(data: linkOutput, encoding: .utf8),
              let url = URL(string: text.trimmingCharacters(in: .newlines)),
              url.scheme == "https", url.host != nil, url.path == "/sign-in",
              url.fragment?.hasPrefix("ticket=") == true else { return origin }
        return url
    }

    /// Whether this Mac reaches the server at its spywake.me address as a browser would. Only this server has the key of
    /// that name's certificate, so any answer over a connection the system trusts comes from it.
    static func opens(_ origin: URL) async -> Bool {
        let session = URLSession(configuration: .ephemeral)
        defer { session.invalidateAndCancel() }
        var request = URLRequest(url: origin, timeoutInterval: 4)
        request.httpMethod = "HEAD"
        return (try? await session.data(for: request)) != nil
    }

    static func read(_ executable: URL, _ arguments: [String]) throws -> Data {
        let process = Process()
        let pipe = Pipe()
        process.executableURL = executable
        process.arguments = arguments
        process.standardOutput = pipe
        // Setup and status output can contain private information.
        process.standardError = FileHandle.nullDevice
        try process.run()
        let deadline = DispatchWorkItem {
            if process.isRunning { process.terminate() }
        }
        DispatchQueue.global(qos: .utility).asyncAfter(deadline: .now() + 2, execute: deadline)
        let data = pipe.fileHandleForReading.readDataToEndOfFile()
        process.waitUntilExit()
        deadline.cancel()
        guard process.terminationStatus == 0 else {
            throw Failure(message: "The server did not answer.")
        }
        return data
    }
}
