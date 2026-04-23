import Foundation
import Network

struct Config {
    let host: NWEndpoint.Host
    let port: NWEndpoint.Port
    let defaultTranscript: String

    static func load() -> Config {
        let env = ProcessInfo.processInfo.environment
        let host = NWEndpoint.Host(env["STACKCHAN_SPEECH_HOST"] ?? "127.0.0.1")
        let portValue = UInt16(env["STACKCHAN_SPEECH_PORT"] ?? "8788") ?? 8788
        let port = NWEndpoint.Port(rawValue: portValue) ?? 8788
        let defaultTranscript = env["STACKCHAN_SPEECH_DEFAULT_TRANSCRIPT"] ?? "こんにちは"
        return Config(host: host, port: port, defaultTranscript: defaultTranscript)
    }
}

struct HttpRequest {
    let method: String
    let path: String
    let query: [String: String]
    let headers: [String: String]
    let body: Data
}

struct HttpResponse {
    let status: Int
    let contentType: String
    let body: HttpResponseBody

    func encoded() -> Data {
        let statusLine: String
        switch status {
        case 200: statusLine = "HTTP/1.1 200 OK\r\n"
        case 404: statusLine = "HTTP/1.1 404 Not Found\r\n"
        case 405: statusLine = "HTTP/1.1 405 Method Not Allowed\r\n"
        default: statusLine = "HTTP/1.1 500 Internal Server Error\r\n"
        }
        var response = statusLine
        response += "Content-Type: \(contentType)\r\n"
        switch body {
        case .fixed(let data):
            response += "Content-Length: \(data.count)\r\n"
        case .chunked:
            response += "Transfer-Encoding: chunked\r\n"
        }
        response += "Connection: close\r\n\r\n"
        return Data(response.utf8)
    }
}

enum HttpResponseBody {
    case fixed(Data)
    case chunked([Data])
}

protocol SpeechEngine: Sendable {
    func transcribe(request: HttpRequest) -> HttpResponse
    func synthesize(request: HttpRequest) -> HttpResponse
    func health() -> HttpResponse
}

final class StubSpeechEngine: SpeechEngine, @unchecked Sendable {
    private let defaultTranscript: String

    init(defaultTranscript: String) {
        self.defaultTranscript = defaultTranscript
    }

    func transcribe(request: HttpRequest) -> HttpResponse {
        let transcript = request.body.isEmpty ? defaultTranscript : "\(defaultTranscript) (\(request.body.count) bytes)"
        let payload = [
            "text": transcript
        ]
        let body = try! JSONSerialization.data(withJSONObject: payload, options: [])
        return HttpResponse(status: 200, contentType: "application/json", body: .fixed(body))
    }

    func synthesize(request: HttpRequest) -> HttpResponse {
        guard
            let payload = try? JSONSerialization.jsonObject(with: request.body) as? [String: Any],
            let text = payload["text"] as? String
        else {
            return HttpResponse(status: 500, contentType: "text/plain", body: .fixed(Data("invalid request".utf8)))
        }

        let sampleRate = payload["sample_rate"] as? Int ?? 24000
        let pcmChunks = makeToneChunks(text: text, sampleRate: sampleRate)
        return HttpResponse(status: 200, contentType: "application/octet-stream", body: .chunked(pcmChunks))
    }

    func health() -> HttpResponse {
        let payload = [
            "ok": true,
            "service": "stackchan-speech",
            "engine": "stub"
        ] as [String : Any]
        let body = try! JSONSerialization.data(withJSONObject: payload, options: [])
        return HttpResponse(status: 200, contentType: "application/json", body: .fixed(body))
    }

    private func makeToneChunks(text: String, sampleRate: Int) -> [Data] {
        let sampleCount = max(sampleRate / 4, text.count * 500)
        let chunkSamples = max(sampleRate / 20, 1)
        var chunks: [Data] = []
        var current = Data(capacity: chunkSamples * 2)
        for index in 0..<sampleCount {
            let t = Float(index) / Float(sampleRate)
            let sample = sinf(t * 440.0 * 2.0 * .pi) * 0.15
            var pcm = Int16(sample * Float(Int16.max))
            current.append(Data(bytes: &pcm, count: 2))
            if current.count >= chunkSamples * 2 {
                chunks.append(current)
                current = Data(capacity: chunkSamples * 2)
            }
        }
        if !current.isEmpty {
            chunks.append(current)
        }
        return chunks
    }
}

final class Server: @unchecked Sendable {
    private let listener: NWListener
    private let engine: SpeechEngine

    init(config: Config, engine: SpeechEngine) throws {
        self.listener = try NWListener(using: .tcp, on: config.port)
        self.engine = engine
        listener.newConnectionHandler = { [weak self] connection in
            self?.handle(connection: connection)
        }
        print("StackChanSpeech listening on http://\(config.host):\(config.port)")
    }

    func run() {
        listener.start(queue: .main)
        dispatchMain()
    }

    private func handle(connection: NWConnection) {
        connection.start(queue: .global())
        readRequest(from: connection, buffer: Data())
    }

    private func readRequest(from connection: NWConnection, buffer: Data) {
        connection.receive(minimumIncompleteLength: 1, maximumLength: 65536) { [weak self] chunk, _, isComplete, error in
            guard let self else { return }
            if let error {
                print("receive error: \(error)")
                connection.cancel()
                return
            }

            var nextBuffer = buffer
            if let chunk {
                nextBuffer.append(chunk)
            }

            if let request = Self.parseRequest(data: nextBuffer) {
                let response = self.route(request: request)
                self.send(response: response, over: connection)
                return
            }

            if isComplete {
                connection.cancel()
                return
            }

            self.readRequest(from: connection, buffer: nextBuffer)
        }
    }

    private func route(request: HttpRequest) -> HttpResponse {
        let response: HttpResponse
        switch (request.method, request.path) {
        case ("GET", "/health"):
            response = engine.health()
        case ("POST", "/v1/audio/transcriptions"):
            response = engine.transcribe(request: request)
        case ("POST", "/v1/audio/speech"):
            response = engine.synthesize(request: request)
        case ("GET", _), ("POST", _):
            response = HttpResponse(status: 404, contentType: "text/plain", body: .fixed(Data("not found".utf8)))
        default:
            response = HttpResponse(status: 405, contentType: "text/plain", body: .fixed(Data("method not allowed".utf8)))
        }
        print("[speech] \(request.method) \(request.path) body=\(request.body.count) status=\(response.status)")
        return response
    }

    private func send(response: HttpResponse, over connection: NWConnection) {
        connection.send(content: response.encoded(), completion: .contentProcessed { [weak self] error in
            guard error == nil else {
                connection.cancel()
                return
            }

            guard let self else {
                connection.cancel()
                return
            }

            self.sendBody(response.body, over: connection)
        })
    }

    private func sendBody(_ body: HttpResponseBody, over connection: NWConnection) {
        switch body {
        case .fixed(let data):
            connection.send(content: data, completion: .contentProcessed { _ in
                connection.cancel()
            })
        case .chunked(let chunks):
            sendChunked(chunks[...], over: connection)
        }
    }

    private func sendChunked(_ chunks: ArraySlice<Data>, over connection: NWConnection) {
        guard let chunk = chunks.first else {
            connection.send(content: Data("0\r\n\r\n".utf8), completion: .contentProcessed { _ in
                connection.cancel()
            })
            return
        }

        var encoded = Data(String(chunk.count, radix: 16).utf8)
        encoded.append(Data("\r\n".utf8))
        encoded.append(chunk)
        encoded.append(Data("\r\n".utf8))
        connection.send(content: encoded, completion: .contentProcessed { [weak self] error in
            guard error == nil, let self else {
                connection.cancel()
                return
            }

            self.sendChunked(chunks.dropFirst(), over: connection)
        })
    }

    private static func parseRequest(data: Data) -> HttpRequest? {
        guard let headerRange = data.range(of: Data("\r\n\r\n".utf8)) else {
            return nil
        }

        let headerData = data[..<headerRange.lowerBound]
        guard let headerText = String(data: headerData, encoding: .utf8) else {
            return nil
        }
        var lines = headerText.components(separatedBy: "\r\n")
        guard let requestLine = lines.first else {
            return nil
        }
        lines.removeFirst()
        let parts = requestLine.split(separator: " ")
        guard parts.count >= 2 else {
            return nil
        }

        let uri = String(parts[1])
        let uriParts = uri.split(separator: "?", maxSplits: 1, omittingEmptySubsequences: false)
        let path = String(uriParts[0])
        let query = uriParts.count > 1 ? parseQuery(String(uriParts[1])) : [:]

        var headers: [String: String] = [:]
        for line in lines {
            let pair = line.split(separator: ":", maxSplits: 1)
            if pair.count == 2 {
                headers[String(pair[0]).lowercased()] = String(pair[1]).trimmingCharacters(in: .whitespaces)
            }
        }

        let contentLength = Int(headers["content-length"] ?? "0") ?? 0
        let bodyStart = headerRange.upperBound
        let totalLength = bodyStart + contentLength
        guard data.count >= totalLength else {
            return nil
        }

        let body = data[bodyStart..<totalLength]
        return HttpRequest(
            method: String(parts[0]),
            path: path,
            query: query,
            headers: headers,
            body: Data(body)
        )
    }

    private static func parseQuery(_ query: String) -> [String: String] {
        Dictionary(uniqueKeysWithValues: query.split(separator: "&").compactMap { part in
            let pieces = part.split(separator: "=", maxSplits: 1)
            guard let key = pieces.first else { return nil }
            let value = pieces.count > 1 ? String(pieces[1]) : ""
            return (String(key), value.removingPercentEncoding ?? value)
        })
    }
}

let config = Config.load()
let engine = StubSpeechEngine(defaultTranscript: config.defaultTranscript)
let server = try Server(config: config, engine: engine)
server.run()
