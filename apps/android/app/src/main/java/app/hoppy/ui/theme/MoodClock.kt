package app.hoppy.ui.theme

/**
 * Home-screen mood timing (pure, no Android: see MoodClockTest). Times are milliseconds on
 * one monotonic clock (the activity passes `SystemClock.elapsedRealtime()`).
 *
 * - [arrival] (files received, a message): [State.WOW] for [wowMs], then [State.AWAKE].
 * - No interaction for [sleepAfterMs] while awake: [State.SLEEP].
 * - [interact] (touch, key, transfer, new device) while asleep: [State.WAKING] (a short joy)
 *   for [wakeMs], then awake. Any interaction or arrival restarts the sleep countdown.
 * - [start] (screen shown): an arrival not yet shown and at most [catchUpMs] old plays
 *   WOW once; the caller remembers what it has shown ([shownArrival]).
 *
 * The caller applies [state] and schedules the next [tick] at [nextChangeAt].
 */
class MoodClock(
    val sleepAfterMs: Long = 120_000L,
    val wowMs: Long = 3_000L,
    val wakeMs: Long = 1_200L,
    val catchUpMs: Long = 30_000L,
) {
    enum class State { AWAKE, WOW, WAKING, SLEEP }

    var state: State = State.AWAKE
        private set

    /** Last arrival time this clock has shown as WOW (0 = none). */
    var shownArrival: Long = 0L
        private set

    private var lastActivity = 0L
    private var until = 0L

    /**
     * Screen shown at [now]: awake, countdown restarted. [lastArrival] = time of the latest
     * arrival (0 = none), [seenArrival] = the latest one already shown on this screen.
     */
    fun start(now: Long, lastArrival: Long, seenArrival: Long): State {
        shownArrival = seenArrival
        lastActivity = now
        state = State.AWAKE
        if (lastArrival > seenArrival && lastArrival > 0L && now - lastArrival in 0..catchUpMs) {
            showWow(now, lastArrival)
        }
        return state
    }

    /** Something arrived at [at] while the screen is visible (seen at [now]). */
    fun arrival(now: Long, at: Long = now): State {
        lastActivity = now
        showWow(now, at)
        return state
    }

    /** A touch, key, transfer or new device: wakes Hoppy, restarts the countdown. */
    fun interact(now: Long): State {
        lastActivity = now
        if (state == State.SLEEP) {
            state = State.WAKING
            until = now + wakeMs
        }
        return state
    }

    /** Advances the timers to [now]. */
    fun tick(now: Long): State {
        if ((state == State.WOW || state == State.WAKING) && now >= until) state = State.AWAKE
        if (state == State.AWAKE && now - lastActivity >= sleepAfterMs) state = State.SLEEP
        return state
    }

    /** When [tick] may next change the state (null while asleep: only an event wakes him). */
    fun nextChangeAt(): Long? = when (state) {
        State.WOW, State.WAKING -> until
        State.AWAKE -> lastActivity + sleepAfterMs
        State.SLEEP -> null
    }

    private fun showWow(now: Long, at: Long) {
        if (at > shownArrival) shownArrival = at
        state = State.WOW
        until = now + wowMs
    }
}
