// "Invia testo": a typed or shared text becomes a plain UTF-8 file that goes through the
// normal send (no protocol logic here, invariant 1). Only local file-name hygiene: the
// receiver runs the spec §4 sanitizer on whatever name arrives. Foundation only (also in
// HoppyTests).
import Foundation

enum TextNote {
    /// Largest text accepted (UTF-8 bytes): 1 MiB.
    static let maxBytes = 1_048_576
    /// Same budget as the core's MAX_NAME_BYTES (the receiver truncates again anyway).
    static let maxNameBytes = 200

    /// "nota-2026-12-13-0930.txt" with `prefix` "nota" (localized by the caller).
    static func defaultName(prefix: String, date: Date = Date()) -> String {
        let f = DateFormatter()
        f.locale = Locale(identifier: "en_US_POSIX")
        f.calendar = Calendar(identifier: .gregorian)
        f.dateFormat = "yyyy-MM-dd-HHmm"
        return "\(prefix)-\(f.string(from: date)).txt"
    }

    static func byteCount(_ text: String) -> Int { text.utf8.count }

    /// True when there is something to send and it fits the limit.
    static func isSendable(_ text: String) -> Bool {
        !text.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty && byteCount(text) <= maxBytes
    }

    /// The local file name: trimmed, no path separators or control characters, no leading
    /// dots (hidden files), `fallback` when empty, ".txt" when there is no extension.
    static func fileName(_ raw: String, fallback: String) -> String {
        var name = String(String.UnicodeScalarView(raw.unicodeScalars.filter {
            !CharacterSet.controlCharacters.contains($0)
        }))
        name = name.replacingOccurrences(of: "/", with: "_")
            .replacingOccurrences(of: "\\", with: "_")
            .replacingOccurrences(of: ":", with: "_")
            .trimmingCharacters(in: .whitespacesAndNewlines)
        while name.hasPrefix(".") { name.removeFirst() }
        name = name.trimmingCharacters(in: .whitespacesAndNewlines)
        if name.isEmpty { name = fallback }
        let ext = (name as NSString).pathExtension
        if ext.isEmpty || ext.contains(" ") { name += ".txt" }
        return truncated(name)
    }

    /// Cuts the stem (on a character boundary) so the whole name fits `maxNameBytes`.
    private static func truncated(_ name: String) -> String {
        guard name.utf8.count > maxNameBytes else { return name }
        let ext = "." + (name as NSString).pathExtension
        var stem = String((name as NSString).deletingPathExtension)
        while !stem.isEmpty && stem.utf8.count + ext.utf8.count > maxNameBytes { stem.removeLast() }
        return (stem.isEmpty ? "nota" : stem) + ext
    }

    enum Failure: Error { case empty, tooLong }

    /// Writes `text` as UTF-8 into a new folder under `root` (the outbox); the caller
    /// removes that folder after the send or on cancel (`Outbox.remove`).
    static func write(_ text: String, name: String, fallback: String, in root: URL) throws -> URL {
        guard !text.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty else { throw Failure.empty }
        guard byteCount(text) <= maxBytes else { throw Failure.tooLong }
        let dir = root.appendingPathComponent(UUID().uuidString, isDirectory: true)
        try FileManager.default.createDirectory(at: dir, withIntermediateDirectories: true)
        let url = dir.appendingPathComponent(fileName(name, fallback: fallback))
        do {
            try Data(text.utf8).write(to: url, options: .atomic)
        } catch {
            try? FileManager.default.removeItem(at: dir)
            throw error
        }
        return url
    }
}
