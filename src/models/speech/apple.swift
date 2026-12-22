// Apple's on-device transcriber exists only in Swift. This is the smallest C
// surface over it. Keep in sync with apple.rs.
import AVFoundation
import Speech

typealias Callback = @convention(c) (UnsafeMutableRawPointer, Int32, UnsafePointer<CChar>) -> Void

private enum Kind: Int32 {
    case partial = 0
    case final
    case ready
    case downloading
    case failed
}

/// No callback starts after `close` returns, so the caller can free its context.
private final class Sink: @unchecked Sendable {
    private let lock = NSLock()
    private var target: (UnsafeMutableRawPointer, Callback)?

    init(_ context: UnsafeMutableRawPointer, _ callback: @escaping Callback) {
        target = (context, callback)
    }

    func send(_ kind: Kind, _ text: String = "") {
        lock.withLock {
            if let (context, callback) = target { callback(context, kind.rawValue, text) }
        }
    }

    func close() {
        lock.withLock { target = nil }
    }
}

private struct Failure: Error, CustomStringConvertible {
    let description: String
}

@available(macOS 26.0, *)
private final class Session {
    enum Command: Sendable {
        case audio([Int16])
        case flush
    }

    let sink: Sink
    let commands: AsyncStream<Command>.Continuation
    private let task: Task<Void, Never>

    init(locale: String, hints: [String], sink: Sink) {
        self.sink = sink
        let (stream, commands) = AsyncStream<Command>.makeStream()
        self.commands = commands
        task = Task {
            do {
                try await Self.run(locale, hints, stream, sink)
            } catch {
                sink.send(.failed, "\(error)")
            }
        }
    }

    func close() {
        sink.close()
        commands.finish()
        task.cancel()
    }

    private static func run(
        _ tag: String, _ hints: [String], _ commands: AsyncStream<Command>, _ sink: Sink
    ) async throws {
        guard SpeechTranscriber.isAvailable,
            let locale = await SpeechTranscriber.supportedLocale(
                equivalentTo: Locale(identifier: tag))
        else {
            throw Failure(description: "This Mac cannot transcribe \(tag) on device")
        }
        let transcriber = SpeechTranscriber(
            locale: locale, transcriptionOptions: [],
            reportingOptions: [.volatileResults, .fastResults], attributeOptions: [])
        if let request = try await AssetInventory.assetInstallationRequest(
            supporting: [transcriber])
        {
            sink.send(.downloading)
            try await request.downloadAndInstall()
        }
        guard
            let format = AVAudioFormat(
                commonFormat: .pcmFormatInt16, sampleRate: 16_000, channels: 1, interleaved: true),
            await transcriber.availableCompatibleAudioFormats.contains(where: {
                $0.commonFormat == format.commonFormat && $0.sampleRate == format.sampleRate
                    && $0.channelCount == format.channelCount
            })
        else {
            throw Failure(description: "The transcriber does not accept 16 kHz mono audio")
        }

        let analyzer = SpeechAnalyzer(modules: [transcriber])
        let context = AnalysisContext()
        context.contextualStrings[.general] = hints
        try await analyzer.setContext(context)
        let (audio, feed) = AsyncStream<AnalyzerInput>.makeStream()
        try await analyzer.start(inputSequence: audio)
        let results = Task {
            do {
                for try await result in transcriber.results {
                    sink.send(result.isFinal ? .final : .partial, String(result.text.characters))
                }
            } catch {
                sink.send(.failed, "\(error)")
            }
        }
        sink.send(.ready)
        for await command in commands {
            switch command {
            case .audio(let samples):
                let count = AVAudioFrameCount(samples.count)
                guard let buffer = AVAudioPCMBuffer(pcmFormat: format, frameCapacity: count),
                    let channel = buffer.int16ChannelData
                else { continue }
                buffer.frameLength = count
                samples.withUnsafeBufferPointer {
                    channel[0].update(from: $0.baseAddress!, count: samples.count)
                }
                feed.yield(AnalyzerInput(buffer: buffer))
            case .flush:
                try await analyzer.finalize(through: nil)
            }
        }
        feed.finish()
        results.cancel()
        await analyzer.cancelAndFinishNow()
    }
}

/// AVAuthorizationStatus. Never prompts.
@_cdecl("dd_microphone_access")
func microphoneAccess() -> Int32 {
    Int32(AVCaptureDevice.authorizationStatus(for: .audio).rawValue)
}

/// Passes the name of the default input to `receive`, if there is one.
@_cdecl("dd_microphone_name")
func microphoneName(_ context: UnsafeMutableRawPointer, _ receive: Callback) {
    if let device = AVCaptureDevice.default(for: .audio) {
        receive(context, 0, device.localizedName)
    }
}

@_cdecl("dd_speech_open")
func speechOpen(
    _ locale: UnsafePointer<CChar>, _ hints: UnsafePointer<CChar>,
    _ context: UnsafeMutableRawPointer, _ callback: @escaping Callback
) -> UnsafeMutableRawPointer? {
    guard #available(macOS 26.0, *) else { return nil }
    let hints = String(cString: hints).split(separator: "\n").map(String.init)
    let session = Session(
        locale: String(cString: locale), hints: hints, sink: Sink(context, callback))
    return Unmanaged.passRetained(session).toOpaque()
}

@_cdecl("dd_speech_push")
func speechPush(_ handle: UnsafeMutableRawPointer, _ samples: UnsafePointer<Int16>, _ count: Int) {
    guard #available(macOS 26.0, *), count > 0 else { return }
    let session = Unmanaged<Session>.fromOpaque(handle).takeUnretainedValue()
    session.commands.yield(.audio(Array(UnsafeBufferPointer(start: samples, count: count))))
}

@_cdecl("dd_speech_flush")
func speechFlush(_ handle: UnsafeMutableRawPointer) {
    guard #available(macOS 26.0, *) else { return }
    Unmanaged<Session>.fromOpaque(handle).takeUnretainedValue().commands.yield(.flush)
}

@_cdecl("dd_speech_close")
func speechClose(_ handle: UnsafeMutableRawPointer) {
    guard #available(macOS 26.0, *) else { return }
    Unmanaged<Session>.fromOpaque(handle).takeRetainedValue().close()
}
