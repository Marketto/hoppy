package app.hoppy.ui

import android.app.Activity
import android.content.Context
import android.content.Intent
import android.os.Bundle
import android.text.Editable
import android.text.TextWatcher
import android.widget.Toast
import androidx.activity.result.contract.ActivityResultContracts
import app.hoppy.R
import app.hoppy.databinding.ActivityTextBinding
import app.hoppy.ui.theme.Mood
import app.hoppy.ui.theme.ThemeFonts
import java.io.File
import java.time.LocalDateTime
import kotlin.concurrent.thread

/**
 * "Send text": a file name (empty = `note-YYYY-MM-DD-HHMM.txt`) and a text of at most
 * [TextNote.MAX_BYTES] UTF-8 bytes. *Next* writes it as a `.txt` file to the private
 * `cache/hoppy-text/<random>/` ([TextNote.Store], off the main thread) and opens the normal
 * device picker ([SendActivity.noteIntent]); the picker deletes the file when it closes. Back
 * from the picker without sending, the text is still here; after a delivery both close.
 * Opened from the home ("Send text") or by [SendActivity] for plain text shared by another
 * app (prefilled, subject → name). Not exported: nothing is sent from here.
 */
class TextActivity : ThemedActivity() {
    private lateinit var b: ActivityTextBinding
    private lateinit var fallbackName: String
    private var over = false
    private var writing = false

    private val picker = registerForActivityResult(ActivityResultContracts.StartActivityForResult()) { result ->
        if (result.resultCode == Activity.RESULT_OK) finish()
    }

    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)
        b = ActivityTextBinding.inflate(layoutInflater)
        setContentView(b.root)
        fallbackName = savedInstanceState?.getString(STATE_FALLBACK)
            ?: getString(R.string.text_default_name, TextNote.stamp(LocalDateTime.now()))
        b.close.setOnClickListener { finish() }
        b.mascot.show(Mood.HAPPY)
        ThemeFonts.applyDisplay(b.title)
        b.nameField.hint = fallbackName
        // The text can be ~1 MiB: too big for the saved state (TransactionTooLargeException),
        // so the field does not save itself; see onSaveInstanceState.
        b.textField.isSaveEnabled = false
        if (savedInstanceState != null) {
            val draft = savedInstanceState.getString(STATE_TEXT)
                ?: synchronized(Companion) { bigDraft.takeIf { savedInstanceState.getLong(STATE_DRAFT) == bigDraftId } }
            if (draft != null) b.textField.setText(draft)
        } else {
            val text = intent.getStringExtra(EXTRA_TEXT)
            if (text != null) b.textField.setText(text)
            val subject = intent.getStringExtra(EXTRA_SUBJECT)?.takeIf { it.isNotBlank() }
            if (subject != null) b.nameField.setText(TextNote.fileName(subject, fallbackName))
        }
        b.textField.addTextChangedListener(object : TextWatcher {
            override fun beforeTextChanged(s: CharSequence?, start: Int, count: Int, after: Int) = Unit
            override fun onTextChanged(s: CharSequence?, start: Int, before: Int, count: Int) = Unit
            override fun afterTextChanged(s: Editable?) = updateCounter(announce = true)
        })
        updateCounter(announce = false)
        b.next.setOnClickListener { next() }
    }

    override fun onSaveInstanceState(outState: Bundle) {
        super.onSaveInstanceState(outState)
        outState.putString(STATE_FALLBACK, fallbackName)
        val text = b.textField.text.toString()
        if (TextNote.utf8Bytes(text) <= MAX_SAVED_BYTES) {
            outState.putString(STATE_TEXT, text)
        } else {
            // Rotation / theme change: kept in memory (lost only if the process dies).
            synchronized(Companion) {
                bigDraft = text
                outState.putLong(STATE_DRAFT, ++bigDraftId)
            }
        }
    }

    override fun onDestroy() {
        if (isFinishing) synchronized(Companion) { bigDraft = null }
        super.onDestroy()
    }

    /** "1.2 KB of 1.0 MB"; over the limit it says so (announced once when crossing it). */
    private fun updateCounter(announce: Boolean) {
        val bytes = TextNote.utf8Bytes(b.textField.text.toString())
        val max = Format.size(TextNote.MAX_BYTES.toLong())
        val nowOver = bytes > TextNote.MAX_BYTES
        b.counter.text = getString(if (nowOver) R.string.text_too_long else R.string.text_counter, Format.size(bytes), max)
        if (announce && nowOver && !over) b.counter.announceForAccessibility(b.counter.text)
        over = nowOver
    }

    private fun next() {
        if (writing) return
        val text = b.textField.text.toString()
        if (!TextNote.fits(text)) {
            val message = if (text.isEmpty()) getString(R.string.text_empty) else b.counter.text
            b.textField.requestFocus()
            b.mascot.show(Mood.OOPS)
            Toast.makeText(this, message, Toast.LENGTH_SHORT).show()
            return
        }
        val name = TextNote.fileName(b.nameField.text.toString(), fallbackName)
        val shortcut = intent.getStringExtra(EXTRA_SHORTCUT)
        val app = applicationContext
        writing = true
        thread(name = "hoppy-text") {
            val file = runCatching { store(app).write(name, text) }
            runOnUiThread {
                writing = false
                if (isFinishing || isDestroyed) {
                    file.getOrNull()?.parentFile?.let { dir -> thread(name = "hoppy-cleanup") { dir.deleteRecursively() } }
                    return@runOnUiThread
                }
                file.fold(
                    onSuccess = { picker.launch(SendActivity.noteIntent(this, store(app).idOf(it), shortcut)) },
                    onFailure = {
                        Toast.makeText(this, getString(R.string.text_write_failed, it.message ?: "?"), Toast.LENGTH_LONG).show()
                    },
                )
            }
        }
    }

    companion object {
        private const val EXTRA_TEXT = "app.hoppy.TEXT"
        private const val EXTRA_SUBJECT = "app.hoppy.SUBJECT"
        private const val EXTRA_SHORTCUT = "app.hoppy.SHORTCUT"
        private const val STATE_FALLBACK = "app.hoppy.STATE_FALLBACK"
        private const val STATE_TEXT = "app.hoppy.STATE_TEXT"
        private const val STATE_DRAFT = "app.hoppy.STATE_DRAFT"
        private const val MAX_SAVED_BYTES = 64 * 1024

        /** Last big text saved across a recreation (one screen at a time). */
        private var bigDraft: String? = null
        private var bigDraftId = 0L

        @Volatile private var storeRef: TextNote.Store? = null

        /** Process-wide store of unsent texts under `cache/hoppy-text/` (its prune runs once). */
        fun store(ctx: Context): TextNote.Store =
            storeRef ?: synchronized(this) {
                storeRef ?: TextNote.Store(File(ctx.applicationContext.cacheDir, TextNote.DIR)).also { storeRef = it }
            }

        /** Home "Send text": empty screen. */
        fun intent(ctx: Context): Intent = Intent(ctx, TextActivity::class.java)

        /** Plain text shared by another app (see [SendActivity]): prefilled, nothing sent yet. */
        fun sharedIntent(ctx: Context, text: String, subject: String?, shortcutId: String?): Intent =
            intent(ctx).putExtra(EXTRA_TEXT, text).apply {
                if (subject != null) putExtra(EXTRA_SUBJECT, subject)
                if (shortcutId != null) putExtra(EXTRA_SHORTCUT, shortcutId)
            }
    }
}
