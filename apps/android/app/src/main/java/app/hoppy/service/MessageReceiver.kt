package app.hoppy.service

import android.content.BroadcastReceiver
import android.content.Context
import android.content.Intent
import app.hoppy.security.Security
import app.hoppy.ui.LinkUi

/**
 * *Copy* on a received-message notification (docs/protocol.md §8). Not exported; the intent
 * carries only the inbox sequence number, the text stays in memory ([Security.links]).
 */
class MessageReceiver : BroadcastReceiver() {
    override fun onReceive(context: Context, intent: Intent) {
        val seq = intent.getLongExtra(EXTRA_SEQ, -1L)
        val message = Security.links.inbox.get(seq) ?: return
        LinkUi.copy(context.applicationContext, message.text)
    }

    companion object {
        const val EXTRA_SEQ = "seq"
    }
}
