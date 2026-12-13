package app.hoppy.ui

import app.hoppy.core.FileNames
import java.io.File
import java.nio.file.Files
import java.time.LocalDateTime
import kotlin.test.Test
import kotlin.test.assertEquals
import kotlin.test.assertFalse
import kotlin.test.assertNotNull
import kotlin.test.assertNull
import kotlin.test.assertTrue

class TextNoteTest {
    private val fallback = "note-2026-12-13-0930.txt"

    @Test
    fun stampIsDateAndMinutes() {
        assertEquals("2026-01-05-0907", TextNote.stamp(LocalDateTime.of(2026, 1, 5, 9, 7, 59)))
    }

    @Test
    fun emptyOrBlankNameUsesFallback() {
        assertEquals(fallback, TextNote.fileName(null, fallback))
        assertEquals(fallback, TextNote.fileName("", fallback))
        assertEquals(fallback, TextNote.fileName("  \n\t ", fallback))
        assertEquals(fallback, TextNote.fileName(" ... ", fallback))
        assertEquals(fallback, TextNote.fileName("\u202E", fallback))
    }

    @Test
    fun trimsAndAddsTxtOnlyWithoutExtension() {
        assertEquals("shopping.txt", TextNote.fileName("  shopping  ", fallback))
        assertEquals("notes.md", TextNote.fileName("notes.md", fallback))
        assertEquals("v1.2 plan.txt", TextNote.fileName("v1.2 plan.txt", fallback))
        assertEquals("draft.txt", TextNote.fileName("draft.", fallback))
        assertEquals("bashrc.txt", TextNote.fileName(".bashrc", fallback))
    }

    @Test
    fun matchesTheReceiverSanitizer() {
        assertEquals("a_b_c.txt", TextNote.fileName("a/b\\c", fallback))
        assertEquals("what_ why_.txt", TextNote.fileName("what? why*", fallback))
        assertEquals("Line one line two.txt", TextNote.fileName("Line one\nline two", fallback))
        assertEquals("evilfdp.exe.txt", TextNote.fileName("evil\u202Efdp.exe.txt", fallback))
        assertEquals("_CON.txt", TextNote.fileName("CON", fallback))
        val inputs = listOf("x", "CON", "a/b", "é".repeat(300), "x".repeat(250) + ".txt", "...a", "Ünïcødé 🐇", "nul.txt")
        for (raw in inputs) {
            val name = TextNote.fileName(raw, fallback)
            assertEquals(name, FileNames.sanitize(name), "receiver keeps \"$name\" as is")
            assertTrue(TextNote.hasExtension(name), name)
            assertTrue(name.toByteArray().size <= FileNames.MAX_NAME_BYTES, name)
        }
        assertTrue(TextNote.fileName("é".repeat(300), fallback).endsWith(".txt"))
    }

    @Test
    fun utf8SizeMatchesEncoder() {
        for (s in listOf("", "abc", "è", "€", "🐇", "a\uD800b", "\uDC00", "ciao 🐇 è €\n")) {
            assertEquals(s.toByteArray(Charsets.UTF_8).size.toLong(), TextNote.utf8Bytes(s), s)
        }
        assertFalse(TextNote.fits(""))
        assertTrue(TextNote.fits("x".repeat(TextNote.MAX_BYTES)))
        assertFalse(TextNote.fits("x".repeat(TextNote.MAX_BYTES + 1)))
        assertFalse(TextNote.fits("è".repeat(TextNote.MAX_BYTES / 2 + 1)))
    }

    @Test
    fun storeWritesFindsAndPrunes() {
        val root = Files.createTempDirectory("hoppy-text-test").toFile()
        try {
            val stale = File(root, "00000000-0000-0000-0000-000000000000").apply { mkdirs() }
            File(stale, "old.txt").writeText("old")
            val store = TextNote.Store(root)
            val file = store.write("ciao.txt", "ciao è 🐇")
            assertFalse(stale.exists(), "leftovers of a killed process go before the first write")
            assertEquals("ciao è 🐇", file.readText(Charsets.UTF_8))
            assertEquals(file, store.find(store.idOf(file)))
            assertNull(store.find("../etc"))
            assertNull(store.find("not-a-uuid"))
            assertNull(store.find("11111111-1111-1111-1111-111111111111"))
            // Pruned once per process: a second call never deletes texts written since.
            store.pruneOnce()
            assertNotNull(store.find(store.idOf(file)))
            file.parentFile.deleteRecursively()
            assertNull(store.find(store.idOf(file)))
        } finally {
            root.deleteRecursively()
        }
    }

    @Test
    fun storeRefusesUnsafeOrHugeInput() {
        val root = Files.createTempDirectory("hoppy-text-test").toFile()
        try {
            val store = TextNote.Store(root)
            assertTrue(runCatching { store.write("../x.txt", "x") }.isFailure)
            assertTrue(runCatching { store.write("x.txt", "x".repeat(TextNote.MAX_BYTES + 1)) }.isFailure)
        } finally {
            root.deleteRecursively()
        }
    }
}
