package com.sahand363.polnet

import android.util.Log
import java.util.concurrent.atomic.AtomicInteger
import java.util.concurrent.atomic.AtomicLong

/** Live counters shown in the app (bytes seen by the proxy) and written to the log. */
object Stats {
    val up = AtomicLong()
    val down = AtomicLong()
    val connections = AtomicInteger()
    /** Outgoing connections the phone could not open (DNS failure, refused, timeout). */
    val connectFails = AtomicLong()
    /** Connections refused because too many were already open. */
    val refused = AtomicLong()
    /** Connections closed because nothing moved for 5 minutes. */
    val idleClosed = AtomicLong()
    /** Open UDP gateway streams and UDP sessions inside them. */
    val udpgwStreams = AtomicInteger()
    val udpSessions = AtomicInteger()

    fun summary(): String =
        "connections=${connections.get()} threads=${Thread.activeCount()} " +
        "udpgw=${udpgwStreams.get()}/${udpSessions.get()} " +
        "up=${up.get() / 1024}KB down=${down.get() / 1024}KB " +
        "connectFails=${connectFails.get()} refused=${refused.get()} idleClosed=${idleClosed.get()} " +
        "dns=${PhoneDns.answered.get()}/${PhoneDns.failed.get()}fail"
}

/**
 * Logcat under the tag "PolNet" (the Windows app's Diagnose reads it with
 * `adb logcat -s PolNet`). Warnings are rate-limited: when the VPN drops,
 * every connection fails at once and would flood the log.
 */
object L {
    const val TAG = "PolNet"
    private val windowStart = AtomicLong(0)
    private val inWindow = AtomicInteger(0)
    private val suppressed = AtomicInteger(0)

    fun i(msg: String) { Log.i(TAG, msg) }

    fun e(msg: String, t: Throwable? = null) { Log.e(TAG, msg, t) }

    /** At most 20 warnings per 10 s. */
    fun w(msg: String) {
        val now = System.currentTimeMillis()
        val start = windowStart.get()
        if (now - start > 10_000 && windowStart.compareAndSet(start, now)) {
            val s = suppressed.getAndSet(0)
            inWindow.set(0)
            if (s > 0) Log.w(TAG, "($s more warnings suppressed)")
        }
        if (inWindow.incrementAndGet() <= 20) Log.w(TAG, msg) else suppressed.incrementAndGet()
    }
}
