package com.sahand363.polnet

import android.net.DnsResolver
import android.os.Build
import android.os.CancellationSignal
import android.annotation.TargetApi
import java.io.DataInputStream
import java.io.EOFException
import java.io.OutputStream
import java.net.SocketTimeoutException
import java.util.concurrent.CountDownLatch
import java.util.concurrent.Executor
import java.util.concurrent.TimeUnit
import java.util.concurrent.atomic.AtomicLong

/**
 * Answers DNS from the PC with the phone's own resolver.
 *
 * The PC sends its DNS as DNS-over-TCP to 1.1.1.1:53 through this proxy. Without
 * this, every lookup was a fresh TCP connection through the VPN to 1.1.1.1,
 * and many timed out. Here each query is handed to Android's resolver
 * (DnsResolver.rawQuery, Android 10+): the same DNS the phone's apps use,
 * going through the VPN, with the phone's cache. On older Android the
 * connection is forwarded to 1.1.1.1 as before.
 */
object PhoneDns {
    val answered = AtomicLong()
    val failed = AtomicLong()

    fun available(): Boolean = Build.VERSION.SDK_INT >= Build.VERSION_CODES.Q

    /** Serves length-prefixed DNS queries (RFC 7766 framing) until the PC closes. */
    @TargetApi(Build.VERSION_CODES.Q)
    fun serveTcp(inp: DataInputStream, out: OutputStream) {
        val resolver = DnsResolver.getInstance()
        while (true) {
            val len = try {
                inp.readUnsignedShort()
            } catch (e: EOFException) {
                return
            } catch (e: SocketTimeoutException) {
                return // the PC kept the connection open but idle: just close it
            }
            if (len < 12) return
            val q = ByteArray(len)
            inp.readFully(q)
            val ans = resolve(resolver, q)
            val reply = if (ans != null) { answered.incrementAndGet(); ans } else { failed.incrementAndGet(); servfail(q) }
            out.write(byteArrayOf((reply.size shr 8).toByte(), reply.size.toByte()))
            out.write(reply)
            out.flush()
        }
    }

    @TargetApi(Build.VERSION_CODES.Q)
    private fun resolve(r: DnsResolver, q: ByteArray): ByteArray? {
        val done = CountDownLatch(1)
        var result: ByteArray? = null
        val cancel = CancellationSignal()
        try {
            r.rawQuery(null, q, DnsResolver.FLAG_EMPTY, Executor { it.run() }, cancel,
                object : DnsResolver.Callback<ByteArray> {
                    override fun onAnswer(answer: ByteArray, rcode: Int) {
                        result = answer
                        done.countDown()
                    }

                    override fun onError(error: DnsResolver.DnsException) {
                        L.w("phone DNS error: ${error.code} ${error.message}")
                        done.countDown()
                    }
                })
        } catch (e: Exception) {
            L.w("phone DNS failed: ${e.javaClass.simpleName} ${e.message}")
            return null
        }
        if (!done.await(8, TimeUnit.SECONDS)) {
            cancel.cancel()
            L.w("phone DNS timed out")
            return null
        }
        return result
    }

    /** The query turned into a SERVFAIL answer (same id and question). */
    private fun servfail(q: ByteArray): ByteArray {
        val r = q.copyOf()
        r[2] = (r[2].toInt() or 0x80).toByte()                     // QR = response
        r[3] = ((r[3].toInt() and 0xF0) or 0x80 or 2).toByte()     // RA, RCODE = SERVFAIL
        return r
    }
}
