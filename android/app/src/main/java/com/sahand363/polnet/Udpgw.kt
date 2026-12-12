package com.sahand363.polnet

import java.io.DataInputStream
import java.io.IOException
import java.io.OutputStream
import java.net.DatagramPacket
import java.net.DatagramSocket
import java.net.InetAddress
import java.net.InetSocketAddress
import java.nio.ByteBuffer
import java.util.concurrent.ConcurrentHashMap
import kotlin.concurrent.thread

/**
 * UDP gateway compatible with tun2proxy's udpgw client.
 *
 * Frame (all big-endian): LEN(2) | FLAGS(1) CONN_ID(2) [ATYP ADDR PORT] DATA
 * FLAGS: 0x01 keepalive, 0x02 data (has address), 0x04 close, 0x20 error.
 * Address uses the SOCKS5 format (ATYP 1 = IPv4, 3 = domain, 4 = IPv6).
 *
 * Each CONN_ID gets its own DatagramSocket. Being sockets of this app, they go
 * through the phone's VPN like everything else.
 */
class Udpgw(private val inp: DataInputStream, private val out: OutputStream) {

    private class Session(val id: Int, val socket: DatagramSocket, val dst: InetSocketAddress)

    private val sessions = ConcurrentHashMap<Int, Session>()
    private val writeLock = Any()

    fun run() {
        try {
            while (true) {
                val len = inp.readUnsignedShort()
                val frame = ByteArray(len)
                inp.readFully(frame)
                handle(frame)
            }
        } catch (_: IOException) {
        } catch (e: Exception) {
            L.e("udpgw stream failed", e)
        } finally {
            for (k in sessions.keys.toList()) {
                sessions.remove(k)?.let { it.socket.close(); Stats.udpSessions.decrementAndGet() }
            }
        }
    }

    private fun handle(p: ByteArray) {
        if (p.size < 3) return
        val flags = p[0].toInt() and 0xff
        val idHi = p[1]
        val idLo = p[2]
        val id = ((idHi.toInt() and 0xff) shl 8) or (idLo.toInt() and 0xff)

        if (flags and 0x01 != 0) { send(byteArrayOf(0x01, idHi, idLo)); return }
        if (flags and 0x04 != 0) {
            sessions.remove(id)?.let { it.socket.close(); Stats.udpSessions.decrementAndGet() }
            return
        }
        if (flags and 0x02 == 0) return

        var i = 3
        if (i >= p.size) return
        val addr: InetAddress = try {
            when (p[i++].toInt() and 0xff) {
                1 -> InetAddress.getByAddress(p.copyOfRange(i, i + 4)).also { i += 4 }
                4 -> InetAddress.getByAddress(p.copyOfRange(i, i + 16)).also { i += 16 }
                3 -> {
                    val l = p[i++].toInt() and 0xff
                    InetAddress.getByName(String(p, i, l, Charsets.US_ASCII)).also { i += l }
                }
                else -> return
            }
        } catch (e: Exception) {
            L.w("udpgw: bad or unresolvable address: ${e.javaClass.simpleName} ${e.message}")
            sendError(idHi, idLo); return
        }
        if (i + 2 > p.size) return
        val port = ((p[i].toInt() and 0xff) shl 8) or (p[i + 1].toInt() and 0xff)
        i += 2
        val dst = InetSocketAddress(addr, port)

        var s = sessions[id]
        if (s == null || s.dst != dst) {
            if (s != null) { s.socket.close() } else { Stats.udpSessions.incrementAndGet() }
            val ds = DatagramSocket()
            ds.soTimeout = 60_000
            s = Session(id, ds, dst)
            sessions[id] = s
            startReceiver(s)
        }
        try {
            s.socket.send(DatagramPacket(p, i, p.size - i, dst))
            Stats.up.addAndGet((p.size - i).toLong())
        } catch (e: IOException) {
            L.w("udpgw: send to $dst failed: ${e.message}")
            sendError(idHi, idLo)
        }
    }

    private fun startReceiver(s: Session) {
        thread(name = "udpgw-recv", isDaemon = true) {
            val buf = ByteArray(65_535)
            try {
                while (true) {
                    val pkt = DatagramPacket(buf, buf.size)
                    s.socket.receive(pkt)
                    val ab = pkt.address.address
                    val bodyLen = 3 + 1 + ab.size + 2 + pkt.length
                    if (bodyLen > 0xffff) continue
                    val frame = ByteBuffer.allocate(bodyLen)
                    frame.put(0x02.toByte())
                    frame.putShort(s.id.toShort())
                    frame.put((if (ab.size == 4) 1 else 4).toByte())
                    frame.put(ab)
                    frame.putShort(pkt.port.toShort())
                    frame.put(buf, 0, pkt.length)
                    send(frame.array())
                    Stats.down.addAndGet(pkt.length.toLong())
                }
            } catch (_: IOException) {
                // idle timeout or closed
            } finally {
                if (sessions.remove(s.id, s)) Stats.udpSessions.decrementAndGet()
                s.socket.close()
            }
        }
    }

    private fun sendError(idHi: Byte, idLo: Byte) = send(byteArrayOf(0x20, idHi, idLo))

    /** Writes one frame body, prefixed with its 2-byte length. */
    private fun send(body: ByteArray) {
        synchronized(writeLock) {
            try {
                out.write(byteArrayOf((body.size shr 8).toByte(), body.size.toByte()))
                out.write(body)
                out.flush()
            } catch (_: IOException) {}
        }
    }
}
