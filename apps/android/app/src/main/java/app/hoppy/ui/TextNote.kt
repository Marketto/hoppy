package app.hoppy.ui

import app.hoppy.core.FileNames
import java.io.File
import java.time.LocalDateTime
import java.time.format.DateTimeFormatter
import java.util.Locale
import java.util.UUID

/**
 * "Send text": a typed (or shared) text becomes an ordinary `.txt` file transfer, no wire
 * change. Pure JVM (no `android.*`) so it is unit-tested (`TextNoteTest`).
 */
object TextNote {
    /** Largest text, in UTF-8 bytes (1 MiB). */
    const val MAX_BYTES = 1 shl 20

    /** Name of the private directory under the app cache. */
    const val DIR = "hoppy-text"

    private const val LAST_RESORT = "note.txt"
    private val STAMP = DateTimeFormatter.ofPattern("yyyy-MM-dd-HHmm", Locale.ROOT)
    private val UUID_RE = Regex("[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}")

    /** `2026-12-13-0930`: the variable part of the default name (`note-…` / `nota-…`). */
    fun stamp(now: LocalDateTime): String = STAMP.format(now)

    /**
     * UTF-8 size of [text] as [write] stores it, without allocating: a lone surrogate counts
     * 1 byte (the encoder writes `?`).
     */
    fun utf8Bytes(text: String): Long {
        var n = 0L
        var i = 0
        while (i < text.length) {
            val c = text[i]
            n += when {
                c.code < 0x80 -> 1
                c.code < 0x800 -> 2
                Character.isHighSurrogate(c) && i + 1 < text.length && Character.isLowSurrogate(text[i + 1]) -> { i++; 4 }
                Character.isSurrogate(c) -> 1
                else -> 3
            }
            i++
        }
        return n
    }

    /** Something to send and within [MAX_BYTES]. */
    fun fits(text: String): Boolean = text.isNotEmpty() && utf8Bytes(text) <= MAX_BYTES

    /**
     * The name the file is sent with, already as the receiver will keep it (spec §4
     * sanitizer, idempotent): line breaks/tabs → spaces, invisible characters dropped,
     * slashes → `_` (a name, not a path), trimmed, [fallback] when nothing is left, `.txt`
     * added when there is no extension.
     */
    fun fileName(raw: String?, fallback: String): String {
        val base = clean(raw) ?: clean(fallback) ?: LAST_RESORT
        if (hasExtension(base)) return base
        return clean("$base.txt") ?: LAST_RESORT
    }

    /** `name.ext` with a non-empty stem and extension. */
    fun hasExtension(name: String): Boolean {
        val dot = name.lastIndexOf('.')
        return dot > 0 && dot < name.length - 1
    }

    private fun clean(raw: String?): String? {
        if (raw == null) return null
        val flat = raw.replace(Regex("[\\r\\n\\t]+"), " ").replace('/', '_').replace('\\', '_')
        val name = FileNames.sanitize(SafeText.stripInvisible(flat).trim()) ?: return null
        return name.takeUnless { it == "." || it == ".." }
    }

    /**
     * Files of not-yet-sent texts: `<root>/<random uuid>/<name>`, one per "Next". The send
     * screen deletes the directory when it is done (sent or closed); [pruneOnce] removes
     * whatever a killed process left behind, exactly once per process and before the first
     * [write], so a new text is never swept away.
     */
    class Store(private val root: File) {
        private val lock = Any()
        private var pruned = false

        /** Deletes every leftover directory (once per process). Blocking. */
        fun pruneOnce() = synchronized(lock) {
            if (pruned) return@synchronized
            pruned = true
            root.listFiles()?.forEach { it.deleteRecursively() }
        }

        /** Writes [text] as UTF-8 to a fresh directory; returns the file. Blocking. */
        fun write(name: String, text: String): File = synchronized(lock) {
            pruneOnce()
            require(name == fileName(name, LAST_RESORT)) { "unsanitized name" }
            val bytes = text.toByteArray(Charsets.UTF_8)
            require(bytes.size <= MAX_BYTES) { "text too long" }
            val dir = File(root, UUID.randomUUID().toString())
            check(dir.mkdirs()) { "cannot create $dir" }
            val file = File(dir, name)
            check(file.canonicalFile.parentFile == dir.canonicalFile) { "unsafe name" }
            file.writeBytes(bytes)
            file
        }

        /** Id to hand to the send screen: the directory name. */
        fun idOf(file: File): String = file.parentFile!!.name

        /** The file written under [id], or null (unknown, malformed or already deleted). */
        fun find(id: String): File? {
            if (!UUID_RE.matches(id)) return null
            val dir = File(root, id)
            val files = dir.listFiles()?.filter { it.isFile } ?: return null
            val file = files.singleOrNull() ?: return null
            return file.takeIf { it.canonicalFile.parentFile == dir.canonicalFile }
        }
    }
}
