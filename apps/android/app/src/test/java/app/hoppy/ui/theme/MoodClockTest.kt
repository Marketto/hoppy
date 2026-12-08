package app.hoppy.ui.theme

import app.hoppy.ui.theme.MoodClock.State
import org.junit.Test
import kotlin.test.assertEquals
import kotlin.test.assertNull

class MoodClockTest {
    private val t0 = 1_000_000L

    @Test
    fun idleFallsAsleepAfterTwoMinutes() {
        val c = MoodClock()
        assertEquals(State.AWAKE, c.start(t0, lastArrival = 0L, seenArrival = 0L))
        assertEquals(t0 + 120_000L, c.nextChangeAt())
        assertEquals(State.AWAKE, c.tick(t0 + 119_999L))
        assertEquals(State.SLEEP, c.tick(t0 + 120_000L))
        assertNull(c.nextChangeAt())
        assertEquals(State.SLEEP, c.tick(t0 + 900_000L))
    }

    @Test
    fun interactionRestartsTheCountdown() {
        val c = MoodClock()
        c.start(t0, 0L, 0L)
        assertEquals(State.AWAKE, c.interact(t0 + 100_000L))
        assertEquals(State.AWAKE, c.tick(t0 + 150_000L))
        assertEquals(t0 + 220_000L, c.nextChangeAt())
        assertEquals(State.SLEEP, c.tick(t0 + 220_000L))
    }

    @Test
    fun touchWakesWithAShortJoy() {
        val c = MoodClock()
        c.start(t0, 0L, 0L)
        c.tick(t0 + 120_000L)
        val now = t0 + 200_000L
        assertEquals(State.WAKING, c.interact(now))
        assertEquals(now + 1_200L, c.nextChangeAt())
        assertEquals(State.WAKING, c.tick(now + 1_199L))
        assertEquals(State.AWAKE, c.tick(now + 1_200L))
        assertEquals(State.AWAKE, c.tick(now + 119_999L))
        assertEquals(State.SLEEP, c.tick(now + 120_000L))
    }

    @Test
    fun arrivalShowsWowThenIdle() {
        val c = MoodClock()
        c.start(t0, 0L, 0L)
        val now = t0 + 5_000L
        assertEquals(State.WOW, c.arrival(now))
        assertEquals(now, c.shownArrival)
        assertEquals(now + 3_000L, c.nextChangeAt())
        assertEquals(State.WOW, c.tick(now + 2_999L))
        assertEquals(State.AWAKE, c.tick(now + 3_000L))
        assertEquals(State.SLEEP, c.tick(now + 120_000L))
    }

    @Test
    fun arrivalWakesASleepingHoppy() {
        val c = MoodClock()
        c.start(t0, 0L, 0L)
        c.tick(t0 + 120_000L)
        assertEquals(State.WOW, c.arrival(t0 + 130_000L))
        assertEquals(State.AWAKE, c.tick(t0 + 133_000L))
    }

    @Test
    fun touchDuringWowKeepsWow() {
        val c = MoodClock()
        c.start(t0, 0L, 0L)
        c.arrival(t0)
        assertEquals(State.WOW, c.interact(t0 + 1_000L))
        assertEquals(State.AWAKE, c.tick(t0 + 3_000L))
    }

    @Test
    fun recentUnseenArrivalPlaysOnceOnStart() {
        val c = MoodClock()
        val arrived = t0 - 30_000L
        assertEquals(State.WOW, c.start(t0, lastArrival = arrived, seenArrival = 0L))
        assertEquals(arrived, c.shownArrival)
        assertEquals(State.AWAKE, c.tick(t0 + 3_000L))
        // Shown again later (screen reopened): already seen, no second WOW.
        assertEquals(State.AWAKE, c.start(t0 + 10_000L, lastArrival = arrived, seenArrival = c.shownArrival))
    }

    @Test
    fun oldArrivalIsNotReplayed() {
        val c = MoodClock()
        assertEquals(State.AWAKE, c.start(t0, lastArrival = t0 - 30_001L, seenArrival = 0L))
        assertEquals(0L, c.shownArrival)
    }

    @Test
    fun noArrivalNoWow() {
        assertEquals(State.AWAKE, MoodClock().start(10L, lastArrival = 0L, seenArrival = 0L))
    }
}
