package app.hoppy.ui

import android.app.Activity
import android.content.ClipData
import android.content.ClipDescription
import android.content.ClipboardManager
import android.content.DialogInterface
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
    fun files(ctx: Context, dir: LinkDir, name: String): String = when (dir) {
        LinkDir.SEND -> ctx.getString(R.string.link_files_send, name)
        LinkDir.RECV -> ctx.getString(R.string.link_files_recv, name)
        LinkDir.BOTH -> ctx.getString(R.string.link_files_both)
        LinkDir.NONE -> ctx.getString(R.string.link_files_none)
    }

    /**
     * AI messages from this phone's view (protocol §8.6): direction plus mode; "none" when the
     * direction is none or the mode is off (no message goes through either way).
     */
    fun messages(ctx: Context, dir: LinkDir, ai: LinkAi, name: String): String {
        if (dir == LinkDir.NONE || ai == LinkAi.OFF) return ctx.getString(R.string.link_msg_none)
        val direction = when (dir) {
            LinkDir.SEND -> ctx.getString(R.string.link_msg_send, name)
            LinkDir.RECV -> ctx.getString(R.string.link_msg_recv, name)
            else -> ctx.getString(R.string.link_msg_both)
        }
        return ctx.getString(if (ai == LinkAi.AUTO) R.string.link_msg_mode_auto else R.string.link_msg_mode_ask, direction)
    }

    /** Two lines: files, then AI messages, from this phone's view. */
    fun describe(ctx: Context, filesDir: LinkDir, msgDir: LinkDir, ai: LinkAi, name: String): String =
        files(ctx, filesDir, name) + "\n" + messages(ctx, msgDir, ai, name)

    /**
     * "Link to <name>": files direction, AI messages direction and AI mode (defaults: both
     * ways, both ways, ask; protocol §8.6). Messages "none" opens with AI off. *Link* is
     * disabled while neither files nor messages are chosen. [verified] false adds the hint to
     * compare the emoji (shown on both screens while the other side decides).
     * [onChosen] gets (files, ai, messages), from this phone's view.
     */
    fun askOptions(activity: Activity, peer: Peer, verified: Boolean, onChosen: (LinkDir, LinkAi, LinkDir) -> Unit) {
        val v = DialogLinkBinding.inflate(activity.layoutInflater)
        val name = SafeText.label(peer.device.name)
        if (!verified) {
            v.linkVerifyHint.text = activity.getString(R.string.link_verify_hint, name)
            v.linkVerifyHint.isVisible = true
        }
        fun choice(id: Int, send: Int, recv: Int, none: Int) = when (id) {
            send -> LinkDir.SEND
            recv -> LinkDir.RECV
            none -> LinkDir.NONE
            else -> LinkDir.BOTH
        }
        fun files() = choice(v.linkDir.checkedRadioButtonId, R.id.linkDirSend, R.id.linkDirRecv, R.id.linkDirNone)
        fun msg() = choice(v.linkMsg.checkedRadioButtonId, R.id.linkMsgSend, R.id.linkMsgRecv, R.id.linkMsgNone)
        val dialog = MaterialAlertDialogBuilder(activity)
            .setTitle(activity.getString(R.string.link_title, name))
            .setView(v.root)
            .setNegativeButton(android.R.string.cancel, null)
            .setPositiveButton(R.string.link_action) { _, _ ->
                val msg = msg()
                // No messages: AI off, which a peer without §8.6 also understands.
                val ai = when {
                    msg == LinkDir.NONE -> LinkAi.OFF
                    v.linkAi.checkedRadioButtonId == R.id.linkAiAuto -> LinkAi.AUTO
                    else -> LinkAi.ASK
                }
                onChosen(files(), ai, msg)
            }
            .show()
        fun refresh() {
            val noMessages = msg() == LinkDir.NONE
            val nothing = noMessages && files() == LinkDir.NONE
            v.linkAiLabel.isEnabled = !noMessages
            v.linkAi.isEnabled = !noMessages
            for (i in 0 until v.linkAi.childCount) v.linkAi.getChildAt(i).isEnabled = !noMessages
            v.linkNothing.isVisible = nothing
            dialog.getButton(DialogInterface.BUTTON_POSITIVE)?.isEnabled = !nothing
        }
        v.linkDir.setOnCheckedChangeListener { _, _ -> refresh() }
        v.linkMsg.setOnCheckedChangeListener { _, _ -> refresh() }
        refresh()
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
