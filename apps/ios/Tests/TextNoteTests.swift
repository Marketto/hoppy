// "Invia testo" file creation (Shared/TextNote.swift): default name, local name hygiene,
// 1 MiB limit, UTF-8 file in its own folder. No protocol here: the receiver sanitizes (§4).
import XCTest

final class TextNoteTests: XCTestCase {
    private var root: URL!

    override func setUpWithError() throws {
        root = FileManager.default.temporaryDirectory.appendingPathComponent("textnote-" + UUID().uuidString)
    }

    override func tearDownWithError() throws {
        try? FileManager.default.removeItem(at: root)
    }

    func testDefaultName() {
        let c = DateComponents(year: 2026, month: 3, day: 7, hour: 9, minute: 5)
        let date = Calendar(identifier: .gregorian).date(from: c)!
        XCTAssertEqual(TextNote.defaultName(prefix: "nota", date: date), "nota-2026-03-07-0905.txt")
    }

    func testFileName() {
        XCTAssertEqual(TextNote.fileName("  ", fallback: "note-x.txt"), "note-x.txt")
        XCTAssertEqual(TextNote.fileName("spesa", fallback: "f.txt"), "spesa.txt")
        XCTAssertEqual(TextNote.fileName(" lista.md ", fallback: "f.txt"), "lista.md")
        XCTAssertEqual(TextNote.fileName("../a/b", fallback: "f.txt"), "_a_b.txt")
        XCTAssertEqual(TextNote.fileName("...", fallback: "f.txt"), "f.txt")
        XCTAssertEqual(TextNote.fileName("a\u{0}b\nc", fallback: "f.txt"), "abc.txt")
        XCTAssertEqual(TextNote.fileName("Ciao. come va", fallback: "f.txt"), "Ciao. come va.txt")
        let long = TextNote.fileName(String(repeating: "è", count: 300) + ".txt", fallback: "f.txt")
        XCTAssertLessThanOrEqual(long.utf8.count, TextNote.maxNameBytes)
        XCTAssertTrue(long.hasSuffix("è.txt"))
        // An extension over 20 bytes is not kept: the whole name is cut, always ≤ 200 bytes.
        let longExt = TextNote.fileName("a." + String(repeating: "x", count: 300), fallback: "f.txt")
        XCTAssertEqual(longExt.utf8.count, TextNote.maxNameBytes)
        XCTAssertTrue(longExt.hasPrefix("a.x"))
        let emojiExt = TextNote.fileName("n." + String(repeating: "🐰", count: 100), fallback: "f.txt")
        XCTAssertLessThanOrEqual(emojiExt.utf8.count, TextNote.maxNameBytes)
        // A 20-byte extension is kept.
        let ext20 = String(repeating: "e", count: 20)
        let kept = TextNote.fileName(String(repeating: "s", count: 300) + "." + ext20, fallback: "f.txt")
        XCTAssertTrue(kept.hasSuffix("." + ext20))
        XCTAssertLessThanOrEqual(kept.utf8.count, TextNote.maxNameBytes)
    }

    func testLimit() {
        XCTAssertFalse(TextNote.isSendable(""))
        // Whitespace is content (as in Rust and Kotlin).
        XCTAssertTrue(TextNote.isSendable(" \n "))
        XCTAssertTrue(TextNote.isSendable(String(repeating: "a", count: TextNote.maxBytes)))
        XCTAssertFalse(TextNote.isSendable(String(repeating: "a", count: TextNote.maxBytes + 1)))
        XCTAssertThrowsError(try TextNote.write(String(repeating: "à", count: TextNote.maxBytes / 2 + 1),
                                                name: "x", fallback: "f.txt", in: root))
        XCTAssertThrowsError(try TextNote.write("", name: "x", fallback: "f.txt", in: root))
        XCTAssertNoThrow(try TextNote.write("  ", name: "x", fallback: "f.txt", in: root))
    }

    func testWrite() throws {
        let text = "Ciao 👋\nseconda riga"
        let url = try TextNote.write(text, name: "", fallback: "nota-2026-01-01-0000.txt", in: root)
        XCTAssertEqual(url.lastPathComponent, "nota-2026-01-01-0000.txt")
        XCTAssertEqual(url.deletingLastPathComponent().deletingLastPathComponent().standardizedFileURL.path,
                       root.standardizedFileURL.path)
        XCTAssertEqual(try Data(contentsOf: url), Data(text.utf8))
    }
}
