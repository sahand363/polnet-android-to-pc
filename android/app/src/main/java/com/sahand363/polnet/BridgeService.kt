package com.sahand363.polnet

import android.app.Notification
import android.app.NotificationChannel
import android.app.NotificationManager
import android.app.PendingIntent
import android.app.Service
import android.content.Context
import android.content.Intent
import android.content.pm.ServiceInfo
import android.os.Build
import android.os.IBinder
import android.os.PowerManager

/**
 * Foreground service that keeps the SOCKS5 proxy alive while the screen is
 * off. The Windows app reaches it through `adb forward tcp:18181 tcp:18181`.
 */
class BridgeService : Service() {

    companion object {
        const val PORT = 18181
        const val EXTRA_LAN = "lan"
        private const val CHANNEL = "bridge"
        private const val NOTIFICATION_ID = 1

        @Volatile var running = false
            private set
        @Volatile var lanEnabled = false
            private set

        fun start(context: Context, lan: Boolean) {
            val i = Intent(context, BridgeService::class.java).putExtra(EXTRA_LAN, lan)
            try {
                if (Build.VERSION.SDK_INT >= 26) context.startForegroundService(i) else context.startService(i)
            } catch (e: Exception) {
                // e.g. Android 12+ refuses when the app isn't in the foreground
                // (screen locked). The user can tap Start in the app instead.
            }
        }

        fun stop(context: Context) {
            context.stopService(Intent(context, BridgeService::class.java))
        }
    }

    private var server: SocksServer? = null
    private var wakeLock: PowerManager.WakeLock? = null
    @Volatile private var statsThread: Thread? = null

    override fun onBind(intent: Intent?): IBinder? = null

    override fun onStartCommand(intent: Intent?, flags: Int, startId: Int): Int {
        // Started by the app with an explicit choice, or by the system / adb
        // (`am start-foreground-service`, restricted to the shell via the DUMP
        // permission in the manifest) without one: then use the saved choice.
        val lan = if (intent?.hasExtra(EXTRA_LAN) == true) intent.getBooleanExtra(EXTRA_LAN, false)
            else getSharedPreferences(MainActivity.PREFS, MODE_PRIVATE).getBoolean(MainActivity.PREF_LAN, false)
        L.i("service start (lan=$lan, by ${if (intent?.hasExtra(EXTRA_LAN) == true) "app" else "adb/system"}, was running=$running) " + Stats.summary())
        goForeground(lan)

        server?.stop()
        server = try {
            SocksServer(PORT, lan, ::isUplinkClient).also { it.start() }
        } catch (e: Exception) {
            L.e("could not open port $PORT", e)
            null
        }
        if (server == null) {
            stopSelf()
            return START_NOT_STICKY
        }
        lanEnabled = lan
        running = true
        startStatsLog()

        if (wakeLock == null) {
            val pm = getSystemService(POWER_SERVICE) as PowerManager
            wakeLock = pm.newWakeLock(PowerManager.PARTIAL_WAKE_LOCK, "PolNet:proxy").apply {
                setReferenceCounted(false)
                acquire()
            }
        }
        return START_STICKY
    }

    /** A line of counters every 30 s while running, for Diagnose. */
    private fun startStatsLog() {
        if (statsThread?.isAlive == true) return
        statsThread = Thread({
            try {
                while (running) {
                    Thread.sleep(30_000)
                    if (running) L.i("stats vpn=${vpnActive()} " + Stats.summary())
                }
            } catch (_: InterruptedException) {}
        }, "stats-log").apply { isDaemon = true; start() }
    }

    /**
     * True when [addr] is inside a subnet of a network the phone itself uses
     * (Wi-Fi it joined, mobile data, ...). Hotspot and USB-tethering clients
     * are on downstream interfaces, which are not among the phone's own
     * networks, so they pass. Cached for a few seconds.
     */
    @Volatile private var uplinkCache: Pair<Long, List<android.net.LinkAddress>>? = null

    private fun isUplinkClient(addr: java.net.InetAddress): Boolean {
        val now = android.os.SystemClock.elapsedRealtime()
        val links = uplinkCache?.takeIf { now - it.first < 5_000 }?.second ?: try {
            val cm = getSystemService(CONNECTIVITY_SERVICE) as android.net.ConnectivityManager
            @Suppress("DEPRECATION")
            cm.allNetworks.flatMap { cm.getLinkProperties(it)?.linkAddresses ?: emptyList() }
        } catch (e: Exception) {
            L.w("cannot read the phone's networks: ${e.message}")
            emptyList()
        }.also { uplinkCache = now to it }
        return links.any { inSubnet(addr, it.address, it.prefixLength) }
    }

    private fun inSubnet(a: java.net.InetAddress, net: java.net.InetAddress, prefix: Int): Boolean {
        val x = a.address
        val y = net.address
        if (x.size != y.size || prefix <= 0) return false
        // A /32 or /128 (VPN tun) only matches itself.
        var bits = prefix.coerceAtMost(x.size * 8)
        var i = 0
        while (bits >= 8) { if (x[i] != y[i]) return false; i++; bits -= 8 }
        if (bits == 0) return true
        val mask = (0xFF shl (8 - bits)) and 0xFF
        return (x[i].toInt() and mask) == (y[i].toInt() and mask)
    }

    private fun vpnActive(): Boolean = try {
        val cm = getSystemService(CONNECTIVITY_SERVICE) as android.net.ConnectivityManager
        cm.getNetworkCapabilities(cm.activeNetwork)?.hasTransport(android.net.NetworkCapabilities.TRANSPORT_VPN) == true
    } catch (_: Exception) { false }

    override fun onTaskRemoved(rootIntent: Intent?) {
        L.i("task removed, scheduling restart")
        // Some phones stop the service when the app is swiped from Recents.
        // Ask to be started again a moment later.
        try {
            val restart = Intent(applicationContext, BridgeService::class.java).putExtra(EXTRA_LAN, lanEnabled)
            val flags = PendingIntent.FLAG_ONE_SHOT or PendingIntent.FLAG_IMMUTABLE
            val pi = if (Build.VERSION.SDK_INT >= 26) PendingIntent.getForegroundService(this, 1, restart, flags)
                     else PendingIntent.getService(this, 1, restart, flags)
            val am = getSystemService(ALARM_SERVICE) as android.app.AlarmManager
            am.set(android.app.AlarmManager.ELAPSED_REALTIME, android.os.SystemClock.elapsedRealtime() + 1500, pi)
        } catch (_: Exception) {}
        super.onTaskRemoved(rootIntent)
    }

    override fun onDestroy() {
        L.i("service stop " + Stats.summary())
        statsThread?.interrupt()
        statsThread = null
        server?.stop()
        server = null
        wakeLock?.let { if (it.isHeld) it.release() }
        wakeLock = null
        running = false
        super.onDestroy()
    }

    private fun goForeground(lan: Boolean) {
        val nm = getSystemService(NOTIFICATION_SERVICE) as NotificationManager
        if (Build.VERSION.SDK_INT >= 26) {
            nm.createNotificationChannel(
                NotificationChannel(CHANNEL, "PolNet", NotificationManager.IMPORTANCE_LOW)
            )
        }
        val open = PendingIntent.getActivity(
            this, 0, Intent(this, MainActivity::class.java),
            PendingIntent.FLAG_UPDATE_CURRENT or PendingIntent.FLAG_IMMUTABLE
        )
        val text = if (lan) "Sharing over USB and Wi-Fi / hotspot" else "Sharing over USB"
        @Suppress("DEPRECATION")
        val builder = if (Build.VERSION.SDK_INT >= 26) Notification.Builder(this, CHANNEL) else Notification.Builder(this)
        val notification = builder
            .setContentTitle("PolNet is on")
            .setContentText(text)
            .setSmallIcon(android.R.drawable.stat_sys_upload)
            .setContentIntent(open)
            .setOngoing(true)
            .build()
        if (Build.VERSION.SDK_INT >= 34) {
            startForeground(NOTIFICATION_ID, notification, ServiceInfo.FOREGROUND_SERVICE_TYPE_SPECIAL_USE)
        } else {
            startForeground(NOTIFICATION_ID, notification)
        }
    }
}
