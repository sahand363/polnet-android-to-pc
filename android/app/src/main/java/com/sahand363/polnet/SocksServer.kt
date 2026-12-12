package com.sahand363.polnet

import java.io.BufferedInputStream
import java.io.DataInputStream
import java.io.IOException
import java.io.InputStream
import java.io.OutputStream
import java.net.InetAddress
import java.net.InetSocketAddress
import java.net.ServerSocket
import java.net.Socket
import java.net.SocketTimeoutException
import java.net.UnknownHostException
import java.util.concurrent.atomic.AtomicLong
import kotlin.concurrent.thread

/**
 * Minimal SOCKS5 + HTTP proxy on one port (no auth; SOCKS CONNECT, HTTP CONNECT and absolute-URI requests).
 *
 * Every outgoing connection is an ordinary socket of THIS app, so Android
 * routes it through whatever VPN is active, exactly like any other app.
 * Domain names are resolved here on the phone, so DNS also goes through the VPN.
 *
 * A CONNECT to 127.0.0.1:[UDPGW_PORT] is not forwarded anywhere: that stream
 * becomes a UDP gateway ([Udpgw]) so UDP works over a TCP-only link (adb forward).
 *
 * @param lan when true, also listen on all interfaces so devices on this
 *            phone's hotspot / USB tethering can use it as a SOCKS5 proxy.
 * @param isUplinkClient tells whether an address belongs to a network the
 *            phone itself is connected to (a café's Wi-Fi, mobile data).
 *            Those clients are refused: only devices connected TO the phone
 *            (its hotspot, whose password is the gate) may use the proxy.
 */
class SocksServer(
    private val port: Int,
    private val lan: Boolean,
    private val isUplinkClient: (InetAddress) -> Boolean = { false },
) {

    companion object {
        const val UDPGW_PORT = 7300
        private const val CONNECT_TIMEOUT_MS = 10_000
        /**
         * Each connection costs two threads. When the phone's VPN drops, the PC
         * keeps retrying and hundreds of connections pile up waiting on the
         * 10 s connect timeout; past this many, new ones are refused at once
         * so the phone (and the VPN app) doesn't run out of memory.
         */
        private const val MAX_CONNECTIONS = 400
        private const val POLL_MS = 30_000
        private const val IDLE_MS = 5 * 60_000L
    }

    @Volatile private var server: ServerSocket? = null

    fun start() {
        val ss = ServerSocket()
        ss.reuseAddress = true
        val bindAddr = if (lan) InetAddress.getByName("0.0.0.0") else InetAddress.getByName("127.0.0.1")
        ss.bind(InetSocketAddress(bindAddr, port), 256)
        server = ss
        L.i("listening on ${bindAddr.hostAddress}:$port")
        thread(name = "socks-accept", isDaemon = true) {
            while (!ss.isClosed) {
                val client = try { ss.accept() } catch (e: IOException) {
                    if (!ss.isClosed) L.e("accept failed, proxy stopped", e)
                    break
                }
                val from = client.inetAddress
                if (lan && !from.isLoopbackAddress && isUplinkClient(from)) {
                    Stats.refused.incrementAndGet()
                    L.w("refused ${from.hostAddress}: it is on the network the phone is connected to, not on its hotspot")
                    closeQuietly(client)
                    continue
                }
                if (Stats.connections.get() >= MAX_CONNECTIONS) {
                    Stats.refused.incrementAndGet()
                    L.w("too many open connections (${Stats.connections.get()}), refusing a new one")
                    closeQuietly(client)
                    continue
                }
                try {
                    thread(name = "socks-conn", isDaemon = true) { handle(client) }
                } catch (e: Throwable) {
                    // OutOfMemoryError "pthread_create failed": too many connections.
                    L.e("cannot start a thread for a new connection (${Stats.summary()})", e)
                    closeQuietly(client)
                }
            }
            L.i("accept loop ended")
        }
    }

    fun stop() {
        try { server?.close() } catch (_: IOException) {}
        server = null
    }

    private fun handle(client: Socket) {
        Stats.connections.incrementAndGet()
        var remote: Socket? = null
        try {
            client.tcpNoDelay = true
            client.soTimeout = 30_000
            val inp = DataInputStream(BufferedInputStream(client.getInputStream(), 32 * 1024))
            val out = client.getOutputStream()

            // First byte decides the protocol: 0x05 = SOCKS5, anything else = HTTP proxy
            // (the Android/Windows Wi-Fi "manual proxy" field only speaks HTTP).
            val first = inp.readUnsignedByte()
            if (first != 5) {
                remote = handleHttp(client, first, inp, out)
                return
            }

            // greeting: VER NMETHODS METHODS...
            val nMethods = inp.readUnsignedByte()
            inp.readFully(ByteArray(nMethods))
            out.write(byteArrayOf(5, 0))
            out.flush()

            // request: VER CMD RSV ATYP DST.ADDR DST.PORT
            if (inp.readUnsignedByte() != 5) return
            val cmd = inp.readUnsignedByte()
            inp.readUnsignedByte()
            val host: String = when (inp.readUnsignedByte()) {
                1 -> ByteArray(4).also { inp.readFully(it) }.let { InetAddress.getByAddress(it).hostAddress!! }
                3 -> ByteArray(inp.readUnsignedByte()).also { inp.readFully(it) }.toString(Charsets.US_ASCII)
                4 -> ByteArray(16).also { inp.readFully(it) }.let { InetAddress.getByAddress(it).hostAddress!! }
                else -> { reply(out, 8); return }
            }
            val port = inp.readUnsignedShort()
            if (cmd != 1) { reply(out, 7); return }

            if (port == UDPGW_PORT && host == "127.0.0.1") {
                reply(out, 0)
                client.soTimeout = 0
                Stats.udpgwStreams.incrementAndGet()
                L.i("udpgw stream opened")
                try { Udpgw(inp, out).run() } finally {
                    Stats.udpgwStreams.decrementAndGet()
                    L.i("udpgw stream closed")
                }
                return
            }

            // Over LAN mode (hotspot / Wi-Fi clients), never let a client reach
            // services on the phone itself (127.0.0.1, adb, other apps' ports).
            if (!client.inetAddress.isLoopbackAddress && isPhoneItself(host)) {
                L.w("LAN client ${client.inetAddress.hostAddress} tried to reach $host:$port on the phone, refused")
                reply(out, 2); return
            }

            // DNS from the PC: answer it with the phone's own resolver.
            if (port == 53 && PhoneDns.available()) {
                reply(out, 0)
                PhoneDns.serveTcp(inp, out)
                return
            }

            val r = Socket()
            remote = r
            try {
                r.connect(InetSocketAddress(host, port), CONNECT_TIMEOUT_MS)
            } catch (e: UnknownHostException) {
                Stats.connectFails.incrementAndGet()
                L.w("DNS failed for $host")
                reply(out, 4); return
            } catch (e: IOException) {
                Stats.connectFails.incrementAndGet()
                L.w("connect $host:$port failed: ${e.javaClass.simpleName} ${e.message}")
                reply(out, 5); return
            }
            r.tcpNoDelay = true
            reply(out, 0)
            client.soTimeout = 0
            relay(client, inp, r)
        } catch (e: java.io.EOFException) {
            // client went away mid-handshake: normal
        } catch (e: SocketTimeoutException) {
            L.w("client sent nothing for 30 s")
        } catch (e: Exception) {
            L.w("connection error: ${e.javaClass.simpleName} ${e.message}")
        } finally {
            closeQuietly(remote)
            closeQuietly(client)
            Stats.connections.decrementAndGet()
        }
    }

    /** Reads one CRLF-terminated header line (without CRLF). */
    private fun readLine(inp: DataInputStream, prefix: Int = -1): String {
        val sb = StringBuilder()
        if (prefix >= 0) sb.append(prefix.toChar())
        while (true) {
            val b = inp.readUnsignedByte()
            if (b == '\n'.code) break
            if (b != '\r'.code) sb.append(b.toChar())
            if (sb.length > 16 * 1024) throw IOException("header too long")
        }
        return sb.toString()
    }

    /** HTTP proxy: CONNECT tunnels (HTTPS) and absolute-URI requests (plain HTTP). */
    private fun handleHttp(client: Socket, first: Int, inp: DataInputStream, out: OutputStream): Socket? {
        val requestLine = readLine(inp, first)
        val headers = ArrayList<String>()
        while (true) {
            val h = readLine(inp)
            if (h.isEmpty()) break
            headers.add(h)
            if (headers.size > 200) throw IOException("too many headers")
        }
        val parts = requestLine.split(' ')
        if (parts.size < 3) { httpError(out, 400, "Bad Request"); return null }
        val method = parts[0]
        val target = parts[1]
        val version = parts[2]

        val host: String
        val port: Int
        var path = ""
        if (method.equals("CONNECT", ignoreCase = true)) {
            val i = target.lastIndexOf(':')
            host = (if (i > 0) target.substring(0, i) else target).trim('[', ']')
            port = if (i > 0) target.substring(i + 1).toIntOrNull() ?: 443 else 443
        } else {
            if (!target.startsWith("http://", ignoreCase = true)) { httpError(out, 400, "Bad Request"); return null }
            val rest = target.substring(7)
            val slash = rest.indexOf('/').let { if (it < 0) rest.length else it }
            val authority = rest.substring(0, slash)
            path = if (slash < rest.length) rest.substring(slash) else "/"
            val i = authority.lastIndexOf(':')
            if (i > 0 && !authority.endsWith("]")) {
                host = authority.substring(0, i).trim('[', ']')
                port = authority.substring(i + 1).toIntOrNull() ?: 80
            } else {
                host = authority.trim('[', ']'); port = 80
            }
        }

        if (!client.inetAddress.isLoopbackAddress && isPhoneItself(host)) {
            L.w("LAN client ${client.inetAddress.hostAddress} tried to reach $host:$port on the phone, refused")
            httpError(out, 403, "Forbidden")
            return null
        }

        val r = Socket()
        try {
            r.connect(InetSocketAddress(host, port), CONNECT_TIMEOUT_MS)
        } catch (e: IOException) {
            Stats.connectFails.incrementAndGet()
            L.w("HTTP proxy: connect $host:$port failed: ${e.javaClass.simpleName} ${e.message}")
            closeQuietly(r)
            httpError(out, 502, "Bad Gateway")
            return null
        }
        r.tcpNoDelay = true

        if (method.equals("CONNECT", ignoreCase = true)) {
            out.write("HTTP/1.1 200 Connection established\r\n\r\n".toByteArray(Charsets.US_ASCII))
            out.flush()
        } else {
            // Forward the request with an origin-form target. Force "Connection: close"
            // so a keep-alive client can't reuse this tunnel for another host.
            val sb = StringBuilder()
            sb.append(method).append(' ').append(path).append(' ').append(version).append("\r\n")
            for (h in headers) {
                val name = h.substringBefore(':').trim().lowercase()
                if (name == "proxy-connection" || name == "proxy-authorization" ||
                    name == "connection" || name == "keep-alive") continue
                sb.append(h).append("\r\n")
            }
            sb.append("Connection: close\r\n\r\n")
            r.getOutputStream().apply { write(sb.toString().toByteArray(Charsets.ISO_8859_1)); flush() }
        }
        client.soTimeout = 0
        relay(client, inp, r)
        return r
    }

    private fun httpError(out: OutputStream, code: Int, msg: String) {
        out.write("HTTP/1.1 $code $msg\r\nContent-Length: 0\r\nConnection: close\r\n\r\n".toByteArray(Charsets.US_ASCII))
        out.flush()
    }

    private fun isPhoneItself(host: String): Boolean {
        val h = host.lowercase().trim('[', ']')
        return h == "localhost" || h.endsWith(".localhost") || h.startsWith("127.") ||
            h == "0.0.0.0" || h == "::1" || h == "0:0:0:0:0:0:0:1" || h == "::"
    }

    private fun reply(out: OutputStream, code: Int) {
        out.write(byteArrayOf(5, code.toByte(), 0, 1, 0, 0, 0, 0, 0, 0))
        out.flush()
    }

    /**
     * Copies both ways until both sides are done. A connection that moves no
     * bytes in either direction for IDLE_MS is closed: when the VPN reconnects
     * or the phone sleeps, sockets can die silently and would otherwise pile up
     * forever (and the PC would end up "connected" with nothing working).
     */
    private fun relay(client: Socket, clientIn: InputStream, remote: Socket) {
        val last = AtomicLong(System.currentTimeMillis())
        try {
            client.keepAlive = true
            remote.keepAlive = true
            client.soTimeout = POLL_MS
            remote.soTimeout = POLL_MS
        } catch (_: IOException) {}
        val upstream = thread(name = "socks-up", isDaemon = true) {
            pump(clientIn, remote.getOutputStream(), Stats.up, last)
            try { remote.shutdownOutput() } catch (_: IOException) {}
        }
        pump(remote.getInputStream(), client.getOutputStream(), Stats.down, last)
        try { client.shutdownOutput() } catch (_: IOException) {}
        upstream.join(60_000)
    }

    private fun pump(from: InputStream, to: OutputStream, counter: AtomicLong, last: AtomicLong) {
        val buf = ByteArray(32 * 1024)
        try {
            while (true) {
                val n = try {
                    from.read(buf)
                } catch (_: SocketTimeoutException) {
                    if (System.currentTimeMillis() - last.get() > IDLE_MS) {
                        Stats.idleClosed.incrementAndGet()
                        break
                    }
                    continue
                }
                if (n < 0) break
                to.write(buf, 0, n)
                to.flush()
                counter.addAndGet(n.toLong())
                last.set(System.currentTimeMillis())
            }
        } catch (_: IOException) {}
    }

    private fun closeQuietly(s: Socket?) {
        try { s?.close() } catch (_: IOException) {}
    }
}
