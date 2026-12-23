import Foundation

/// One line of `deskdive listen --feed`, or of the panel's standard input.
/// Keep in sync with `Feed` in src/listen.rs.
struct FeedEvent: Decodable, Sendable {
    enum Kind: String, Decodable, Sendable {
        case downloading, ready, level, awake, asleep, partial, utterance, stopped, error
    }

    let event: Kind
    var text: String?
    var value: Double?
    var code: String?
}

/// Reads events from a pipe until it closes.
struct Feed: Sendable {
    let events: AsyncStream<FeedEvent>

    init(_ pipe: FileHandle) {
        events = AsyncStream { continuation in
            let reader = Task.detached {
                let decoder = JSONDecoder()
                do {
                    for try await line in pipe.bytes.lines {
                        if let event = try? decoder.decode(FeedEvent.self, from: Data(line.utf8)) {
                            continuation.yield(event)
                        }
                    }
                } catch {}
                continuation.finish()
            }
            continuation.onTermination = { _ in reader.cancel() }
        }
    }
}

/// The transcriber runs in the bundled command-line tool. macOS counts it as part
/// of this app, so the microphone is allowed once, for DeskDive.
final class Transcriber {
    private let process = Process()
    let feed: Feed

    init() throws {
        let output = Pipe()
        process.executableURL = Bundle.main.bundleURL
            .appending(path: "Contents/Helpers/deskdive")
        process.arguments = ["listen", "--feed"]
        process.standardInput = FileHandle.nullDevice
        process.standardOutput = output
        process.standardError = FileHandle.nullDevice
        feed = Feed(output.fileHandleForReading)
        try process.run()
    }

    func stop() {
        if process.isRunning { process.terminate() }
    }

    deinit { stop() }
}
