package app.hoppy.core

import java.io.File

/** Receiver-side name sanitizing (spec §4). Vectors: docs/test-vectors.json. */
object FileNames {
    /** Windows device names (spec §4 step 7), compared ASCII case-insensitively with the stem. */
    private val RESERVED = setOf("CON", "PRN", "AUX", "NUL", "CONIN$", "CONOUT$") +
        listOf("COM", "LPT").flatMap { d -> ((1..9).map { "$it" } + listOf("\u00B9", "\u00B2", "\u00B3")).map { d + it } }

    /** Longest sanitized name in UTF-8 bytes (spec §4); with `.hoppy-part` + ` (n)` it fits 255. */
    const val MAX_NAME_BYTES = 200
    const val MAX_EXT_BYTES = 20

    /** Null when nothing usable is left (the offer is invalid). Lengths count UTF-8 bytes. */
    fun sanitize(raw: String): String? {
        if (!isWellFormed(raw)) return null // not UTF-8 (Rust refuses the JSON)
        val last = raw.replace('\\', '/').substringAfterLast('/')
        val cleaned = buildString {
            last.codePoints().forEach { cp ->
                when {
                    cp <= 0x1F || cp == 0x7F -> Unit
                    cp < 0x80 && cp.toChar() in "<>:\"|?*" -> append('_')
                    else -> appendCodePoint(cp)
                }
            }
        }
        if (trim(cleaned).isEmpty()) return null
        val name = fit(cleaned)
        // The prefix may add the 201st byte: fit again (the stem keeps its `_`).
        return if (isReserved(name)) fit("_$name") else name
    }

    private fun trim(s: String): String = s.trim { it == ' ' || it == '.' }

    /** Spec §4 steps 4 and 6: trim, truncate to [MAX_NAME_BYTES], trim again. */
    private fun fit(s: String): String = trim(truncate(trim(s)))

    /** Stem = text before the first `.`, trailing spaces ignored (`CON .txt` opens the device). */
    private fun isReserved(name: String): Boolean {
        val stem = name.substringBefore('.').trimEnd(' ')
        return stem.map { if (it in 'a'..'z') it - 32 else it }.joinToString("") in RESERVED
    }

    private fun isWellFormed(s: String): Boolean {
        var i = 0
        while (i < s.length) {
            val c = s[i]
            if (c.isHighSurrogate() && i + 1 < s.length && s[i + 1].isLowSurrogate()) {
                i += 2
                continue
            }
            if (c.isSurrogate()) return false
            i++
        }
        return true
    }

    private fun utf8Len(s: String): Int = s.codePoints().map { cpBytes(it) }.sum()

    private fun cpBytes(cp: Int): Int = when {
        cp < 0x80 -> 1
        cp < 0x800 -> 2
        cp < 0x10000 -> 3
        else -> 4
    }

    /** Longest prefix of at most [max] UTF-8 bytes that does not split a code point. */
    private fun prefixBytes(s: String, max: Int): String {
        var bytes = 0
        var i = 0
        while (i < s.length) {
            val cp = s.codePointAt(i)
            if (bytes + cpBytes(cp) > max) break
            bytes += cpBytes(cp)
            i += Character.charCount(cp)
        }
        return s.substring(0, i)
    }

    private fun truncate(name: String): String {
        if (utf8Len(name) <= MAX_NAME_BYTES) return name
        val dot = name.lastIndexOf('.')
        if (dot > 0) {
            val ext = name.substring(dot)
            val extBytes = utf8Len(ext)
            if (extBytes - 1 <= MAX_EXT_BYTES) return prefixBytes(name.substring(0, dot), MAX_NAME_BYTES - extBytes) + ext
        }
        return prefixBytes(name, MAX_NAME_BYTES)
    }

    /**
     * `name`, `name (1).ext`, `name (2).ext`, … — first that does not exist in [dir]. Only a
     * hint (another thread may take it first): code that creates or publishes a file walks
     * [candidates] with an exclusive operation instead.
     */
    fun uniqueFile(dir: File, name: String): File = candidates(dir, name).first { !it.exists() }

    /** `dir/name`, `dir/name (1).ext`, `dir/name (2).ext`, … (spec §4 clash rule), endless. */
    fun candidates(dir: File, name: String): Sequence<File> {
        val dot = name.lastIndexOf('.')
        val (stem, ext) = if (dot > 0) name.substring(0, dot) to name.substring(dot) else name to ""
        return sequenceOf(File(dir, name)) + generateSequence(1) { it + 1 }.map { File(dir, "$stem ($it)$ext") }
    }
}
