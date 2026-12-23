import AppKit

/// Where spoken or typed text goes. Both open in the Claude app, with the text
/// waiting in the message field. Nothing is sent until the person presses Return there.
enum Destination: Sendable {
    case chat, code

    /// The routes the Claude app's own Services and Dock menu use.
    func link(_ text: String) -> URL {
        var link = URLComponents()
        link.scheme = "claude"
        link.host = self == .chat ? "claude.ai" : "code"
        link.path = "/new"
        var items = [URLQueryItem]()
        if self == .chat { items.append(URLQueryItem(name: "surface", value: "chat")) }
        if !text.isEmpty { items.append(URLQueryItem(name: "q", value: text)) }
        link.queryItems = items.isEmpty ? nil : items
        // A plus sign is legal in a query, but the app would read it as a space.
        link.percentEncodedQuery = link.percentEncodedQuery?
            .replacingOccurrences(of: "+", with: "%2B")
        return link.url!
    }

    /// False if no app handles the link, which means Claude is not installed.
    @MainActor
    @discardableResult
    func open(_ text: String) -> Bool {
        NSWorkspace.shared.open(link(text.trimmingCharacters(in: .whitespacesAndNewlines)))
    }
}
