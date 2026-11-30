package app.hoppy.ui

import android.app.Activity
import android.content.ClipData
import android.content.ClipDescription
import android.content.ClipboardManager
import android.content.Context
import android.os.Build
import android.os.PersistableBundle
import android.text.format.DateFormat
import android.widget.Toast
import androidx.core.view.isVisible
import app.hoppy.Node
import app.hoppy.R
import app.hoppy.core.InboxMessage
import app.hoppy.core.Link
import app.hoppy.core.LinkAi
import app.hoppy.core.LinkDir
import app.hoppy.core.Message
import app.hoppy.core.Peer
import app.hoppy.core.TransferClient
import app.hoppy.databinding.DialogLinkBinding
import app.hoppy.security.Security
import com.google.android.material.dialog.MaterialAlertDialogBuilder
import java.util.Date
import kotlin.concurrent.thread

/**
 * Links and messages in the UI (docs/protocol.md §8, ADR 0012): labels (always from this
 * phone's view), the "Link to …" options dialog, closing a link, the received-messages list
 * and copying a message. Links and messages live in [Security.links], in memory only.
 */
object LinkUi {
    /** Files direction from this phone's view, for a link with [name]. */
    fun direction(ctx: Context, dir: LinkDir, name: String): String = when (dir) {
        LinkDir.SEND -> ctx.getString(R.string.link_dir_send, name)
        LinkDir.RECV -> ctx.getString(R.string.link_dir_recv, name)
        LinkDir.BOTH -> ctx.getString(R.string.link_dir_both)
    }

    fun ai(ctx: Context, ai: LinkAi): String = ctx.getString(
        when (ai) {
            LinkAi.OFF -> R.string.link_ai_off
            LinkAi.ASK -> R.string.link_ai_ask
            LinkAi.AUTO -> R.string.link_ai_auto
        },
    )

    /**
     * "Link to <name>": direction + AI messages (defaults: both ways, AI off). [verified] false
     * adds the hint to compare the emoji (shown on both screens while the other side decides).
     */
    fun askOptions(activity: Activity, peer: Peer, verified: Boolean, onChosen: (LinkDir, LinkAi) -> Unit) {
        val v = DialogLinkBinding.inflate(activity.layoutInflater)
        val name = SafeText.label(peer.device.name)
        if (!verified) {
            v.linkVerifyHint.text = activity.getString(R.string.link_verify_hint, name)
            v.linkVerifyHint.isVisible = true
        }
        MaterialAlertDialogBuilder(activity)
            .setTitle(activity.getString(R.string.link_title, name))
            .setView(v.root)
            .setNegativeButton(android.R.string.cancel, null)
            .setPositiveButton(R.string.link_action) { _, _ ->
                val dir = when (v.linkDir.checkedRadioButtonId) {
                    R.id.linkDirSend -> LinkDir.SEND
                    R.id.linkDirRecv -> LinkDir.RECV
                    else -> LinkDir.BOTH
                }
                val ai = when (v.linkAi.checkedRadioButtonId) {
                    R.id.linkAiAsk -> LinkAi.ASK
                    R.id.linkAiAuto -> LinkAi.AUTO
                    else -> LinkAi.OFF
                }
                onChosen(dir, ai)
            }
            .show()
    }

    /** Ends [link] now and tells the other device with a `close`, best effort, off the main thread. */
    fun close(ctx: Context, link: Link) {
        val app = ctx.applicationContext
        Security.links.remove(link.id)
        Toast.makeText(app, app.getString(R.string.link_closed, SafeText.label(link.peerName)), Toast.LENGTH_SHORT).show()
        thread(name = "hoppy-link-close") {
            val held = Node.acquire(app)
            try {
                val peer = Node.peers().firstOrNull { it.device.id == link.peerId }
                runCatching { TransferClient.closeLink(peer, Security.local(app), link, Node.node()) }
            } finally {
                if (held) Node.release()
            }
        }
    }

    /** Copies the original text of a received message (marked sensitive on Android 13+). */
    fun copy(ctx: Context, text: String) {
        val cm = ctx.getSystemService(ClipboardManager::class.java) ?: return
        val clip = ClipData.newPlainText(ctx.getString(R.string.messages_title), text)
        if (Build.VERSION.SDK_INT >= 33) {
            clip.description.extras = PersistableBundle().apply { putBoolean(ClipDescription.EXTRA_IS_SENSITIVE, true) }
        }
        runCatching { cm.setPrimaryClip(clip) }
        // Android 13+ confirms copies itself.
        if (Build.VERSION.SDK_INT < 33) Toast.makeText(ctx, R.string.message_copied, Toast.LENGTH_SHORT).show()
    }

    /** "AI prompt from X", "Files from X" (a files offer filed under a channel), + " · channel Y" off the default channel. */
    fun title(ctx: Context, m: InboxMessage): String {
        val base = ctx.getString(
            when {
                m.isFiles -> R.string.message_files_from
                m.kind == Message.PROMPT -> R.string.message_prompt_from
                else -> R.string.message_from
            },
            SafeText.label(m.peerName),
        )
        return base + channelSuffix(ctx, m.channel)
    }

    /** " · channel Y" (protocol §8.5), or "" for the default channel. Channels are plain ASCII (validated by the core). */
    fun channelSuffix(ctx: Context, channel: String?): String =
        if (channel.isNullOrEmpty()) "" else " · " + ctx.getString(R.string.message_channel, channel)

    /** Received messages, newest first; tap copies one; *Clear* empties the inbox. */
    fun showMessages(activity: Activity) {
        val inbox = Security.links.inbox
        val list = inbox.messages().asReversed()
        val time = DateFormat.getTimeFormat(activity)
        val items = list.map { m ->
            "${title(activity, m)} · ${time.format(Date(m.receivedAt))}\n${SafeText.messagePreview(m.text, 240)}"
        }.toTypedArray<CharSequence>()
        MaterialAlertDialogBuilder(activity)
            .setTitle(R.string.messages_title)
            .setItems(items) { _, which -> copy(activity, list[which].text) }
            .setNeutralButton(R.string.messages_clear) { _, _ -> inbox.clear() }
            .setPositiveButton(android.R.string.ok, null)
            .show()
        Toast.makeText(activity, R.string.messages_hint, Toast.LENGTH_SHORT).show()
    }
}
