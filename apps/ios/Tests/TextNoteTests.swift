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
    }

    func testLimit() {
        XCTAssertFalse(TextNote.isSendable(" \n "))
        XCTAssertTrue(TextNote.isSendable(String(repeating: "a", count: TextNote.maxBytes)))
        XCTAssertFalse(TextNote.isSendable(String(repeating: "a", count: TextNote.maxBytes + 1)))
        XCTAssertThrowsError(try TextNote.write(String(repeating: "à", count: TextNote.maxBytes / 2 + 1),
                                                name: "x", fallback: "f.txt", in: root))
        XCTAssertThrowsError(try TextNote.write("  ", name: "x", fallback: "f.txt", in: root))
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
