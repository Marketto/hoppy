package app.hoppy.service

import android.content.BroadcastReceiver
import android.content.Context
import android.content.Intent

/** Accept / Decline / Always accept (messages only) buttons of the incoming-offer notification. */
class DecisionReceiver : BroadcastReceiver() {
    override fun onReceive(context: Context, intent: Intent) {
        val id = intent.getIntExtra(EXTRA_ID, -1)
        val answer = when {
            !intent.getBooleanExtra(EXTRA_ACCEPT, false) -> ReceiveService.Answer.DECLINE
            intent.getBooleanExtra(EXTRA_ALWAYS, false) -> ReceiveService.Answer.ALWAYS
            else -> ReceiveService.Answer.ACCEPT
        }
        ReceiveService.pending[id]?.complete(answer)
    }

    companion object {
        const val EXTRA_ID = "id"
        const val EXTRA_ACCEPT = "accept"
        /** With [EXTRA_ACCEPT]: "always accept until Hoppy closes" (honoured only where it was offered). */
        const val EXTRA_ALWAYS = "always"
    }
}
