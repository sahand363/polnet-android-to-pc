package com.sahand363.polnet

import android.Manifest
import android.app.Activity
import android.content.Intent
import android.content.pm.PackageManager
import android.graphics.Color
import android.graphics.Typeface
import android.graphics.drawable.GradientDrawable
import android.net.ConnectivityManager
import android.net.NetworkCapabilities
import android.os.Build
import android.os.Bundle
import android.os.Handler
import android.os.Looper
import android.text.SpannableStringBuilder
import android.text.Spanned
import android.text.style.ForegroundColorSpan
import android.util.TypedValue
import android.view.Gravity
import android.view.View
import android.widget.LinearLayout
import android.widget.Switch
import android.widget.TextView
import java.net.Inet4Address
import java.net.NetworkInterface

/**
 * One screen: a big round Start/Stop button, whether this app's traffic goes
 * through a VPN, live counters, and an optional "share on Wi-Fi / hotspot".
 *
 * Opened by the Windows app with `--ez autostart true`, it starts the proxy
 * service right away.
 */
class MainActivity : Activity() {

    companion object {
        const val PREFS = "polnet"
        const val PREF_LAN = "lan"
        private const val BG = 0xFF0E0F13.toInt()
        private const val CARD = 0xFF181A20.toInt()
        private const val TEXT = 0xFFE8EAF0.toInt()
        private const val MUTED = 0xFF8A8F9C.toInt()
        private const val ACCENT = 0xFF34D399.toInt()
        private const val IDLE = 0xFF464A56.toInt()
        private const val WARN = 0xFFFBBF24.toInt()
    }

    private val handler = Handler(Looper.getMainLooper())
    private lateinit var button: TextView
    private lateinit var buttonSub: TextView
    private lateinit var vpnLine: TextView
    private lateinit var statsLine: TextView
    private lateinit var graph: TrafficGraph
    private lateinit var lanSwitch: Switch
    private lateinit var lanHint: TextView

    private var lastUp = 0L
    private var lastDown = 0L
    private var lastTick = 0L

    private val tick = object : Runnable {
        override fun run() {
            refresh()
            handler.postDelayed(this, 1000)
        }
    }

    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)
        @Suppress("DEPRECATION")
        window.statusBarColor = BG
        @Suppress("DEPRECATION")
        window.navigationBarColor = BG
        setContentView(buildUi())
        if (Build.VERSION.SDK_INT >= 33 &&
            checkSelfPermission(Manifest.permission.POST_NOTIFICATIONS) != PackageManager.PERMISSION_GRANTED
        ) {
            requestPermissions(arrayOf(Manifest.permission.POST_NOTIFICATIONS), 1)
        }
        askBatteryExemption()
        handleAutostart(intent)
    }

    /** Asks once to be exempt from battery optimisation, so Android doesn't kill the proxy. */
    @android.annotation.SuppressLint("BatteryLife")
    private fun askBatteryExemption() {
        if (Build.VERSION.SDK_INT < 23) return
        val pm = getSystemService(POWER_SERVICE) as android.os.PowerManager
        if (pm.isIgnoringBatteryOptimizations(packageName)) return
        val prefs = getSharedPreferences(PREFS, MODE_PRIVATE)
        if (prefs.getBoolean("asked_battery", false)) return
        prefs.edit().putBoolean("asked_battery", true).apply()
        try {
            startActivity(
                Intent(android.provider.Settings.ACTION_REQUEST_IGNORE_BATTERY_OPTIMIZATIONS)
                    .setData(android.net.Uri.parse("package:$packageName"))
            )
        } catch (_: Exception) {}
    }

    override fun onNewIntent(intent: Intent) {
        super.onNewIntent(intent)
        handleAutostart(intent)
    }

    private fun handleAutostart(intent: Intent?) {
        if (intent?.getBooleanExtra("autostart", false) == true && !BridgeService.running) {
            BridgeService.start(this, lanPref())
        }
    }

    override fun onResume() {
        super.onResume()
        handler.post(tick)
    }

    override fun onPause() {
        handler.removeCallbacks(tick)
        super.onPause()
    }

    private fun lanPref() = getSharedPreferences(PREFS, MODE_PRIVATE).getBoolean(PREF_LAN, false)

    // ---------------------------------------------------------------- UI

    private fun dp(v: Int) = TypedValue.applyDimension(TypedValue.COMPLEX_UNIT_DIP, v.toFloat(), resources.displayMetrics).toInt()

    private fun text(size: Float, color: Int, bold: Boolean = false) = TextView(this).apply {
        setTextSize(TypedValue.COMPLEX_UNIT_SP, size)
        setTextColor(color)
        gravity = Gravity.CENTER
        if (bold) typeface = Typeface.create("sans-serif-medium", Typeface.NORMAL)
    }

    private fun buildUi(): View {
        val root = LinearLayout(this).apply {
            orientation = LinearLayout.VERTICAL
            gravity = Gravity.CENTER_HORIZONTAL
            setBackgroundColor(BG)
            setPadding(dp(24), dp(48), dp(24), dp(24))
        }
        root.addView(text(22f, TEXT, bold = true).apply { text = "PolNet" })
        root.addView(text(13f, MUTED).apply { text = "Share this phone's internet, after its VPN" })
        root.addView(text(11f, MUTED).apply {
            text = "v" + try { packageManager.getPackageInfo(packageName, 0).versionName } catch (_: Exception) { "?" }
        })

        // big round button
        val size = dp(196)
        val frame = LinearLayout(this).apply {
            orientation = LinearLayout.VERTICAL
            gravity = Gravity.CENTER
            isClickable = true
            setOnClickListener { toggle() }
        }
        button = text(20f, TEXT, bold = true)
        buttonSub = text(12f, MUTED)
        frame.addView(button)
        frame.addView(buttonSub)
        root.addView(frame, LinearLayout.LayoutParams(size, size).apply {
            topMargin = dp(48); bottomMargin = dp(36)
        })

        vpnLine = text(14f, MUTED)
        root.addView(vpnLine)
        statsLine = text(13f, MUTED).apply { setPadding(0, dp(10), 0, 0) }
        root.addView(statsLine)
        graph = TrafficGraph(this)
        root.addView(graph, LinearLayout.LayoutParams(
            LinearLayout.LayoutParams.MATCH_PARENT, dp(84)
        ).apply { topMargin = dp(12) })

        // Wi-Fi / hotspot card
        val card = LinearLayout(this).apply {
            orientation = LinearLayout.VERTICAL
            setPadding(dp(18), dp(14), dp(18), dp(14))
            background = GradientDrawable().apply { setColor(CARD); cornerRadius = dp(16).toFloat() }
        }
        lanSwitch = Switch(this).apply {
            text = "Also share on Wi-Fi / hotspot"
            setTextColor(TEXT)
            setTextSize(TypedValue.COMPLEX_UNIT_SP, 14f)
            isChecked = lanPref()
            setOnCheckedChangeListener { _, on ->
                getSharedPreferences(PREFS, MODE_PRIVATE).edit().putBoolean(PREF_LAN, on).apply()
                if (BridgeService.running) BridgeService.start(this@MainActivity, on)
                refresh()
            }
        }
        lanHint = TextView(this).apply {
            setTextSize(TypedValue.COMPLEX_UNIT_SP, 12f)
            setTextColor(MUTED)
            setPadding(0, dp(6), 0, 0)
        }
        card.addView(lanSwitch)
        card.addView(lanHint)
        root.addView(card, LinearLayout.LayoutParams(
            LinearLayout.LayoutParams.MATCH_PARENT, LinearLayout.LayoutParams.WRAP_CONTENT
        ).apply { topMargin = dp(32) })

        root.addView(text(11.5f, MUTED).apply {
            text = "USB: turn on USB debugging, plug in, press Connect on Windows."
            setPadding(0, dp(24), 0, 0)
        })
        return root
    }

    private fun toggle() {
        if (BridgeService.running) BridgeService.stop(this) else BridgeService.start(this, lanPref())
        handler.postDelayed({ refresh() }, 300)
    }

    private fun refresh() {
        val on = BridgeService.running
        val ring = if (on) ACCENT else IDLE
        (button.parent as View).background = GradientDrawable().apply {
            shape = GradientDrawable.OVAL
            setColor(CARD)
            setStroke(dp(4), ring)
        }
        button.text = if (on) "ON" else "START"
        button.setTextColor(if (on) ACCENT else TEXT)
        buttonSub.text = if (on) "tap to stop" else "tap to share"

        val vpn = vpnActive()
        vpnLine.text = if (vpn) "●  VPN active — traffic leaves through it" else "●  No VPN detected for this app"
        vpnLine.setTextColor(if (vpn) ACCENT else WARN)

        val now = System.currentTimeMillis()
        val up = Stats.up.get()
        val down = Stats.down.get()
        if (lastTick > 0 && now > lastTick) {
            val dt = (now - lastTick) / 1000.0
            val downBps = if (on) (down - lastDown) / dt else 0.0
            val upBps = if (on) (up - lastUp) / dt else 0.0
            statsLine.text = if (on) SpannableStringBuilder().apply {
                colored("↓ ${rate(downBps)}", TrafficGraph.DOWN)
                append("   ")
                colored("↑ ${rate(upBps)}", TrafficGraph.UP)
                append("   ·   ${Stats.connections.get()} connections")
            } else "Not sharing"
            graph.push(downBps, upBps)
        }
        lastUp = up; lastDown = down; lastTick = now

        lanHint.text = if (lanSwitch.isChecked) {
            val ip = lanIp()
            if (ip != null) "Other devices: proxy (SOCKS5/HTTP)  $ip : ${BridgeService.PORT}"
            else "Turn on the hotspot, then use this phone's IP, port ${BridgeService.PORT}"
        } else "Off: only the USB-connected computer can use it"
    }

    /** True when this app's own traffic goes through a VPN (honours split tunnelling). */
    private fun vpnActive(): Boolean {
        val cm = getSystemService(CONNECTIVITY_SERVICE) as ConnectivityManager
        val net = cm.activeNetwork ?: return false
        return cm.getNetworkCapabilities(net)?.hasTransport(NetworkCapabilities.TRANSPORT_VPN) == true
    }

    /** Best guess at this phone's address on its hotspot / Wi-Fi. */
    private fun lanIp(): String? = try {
        NetworkInterface.getNetworkInterfaces().toList()
            .filter { it.isUp && !it.isLoopback && !it.name.startsWith("tun") && !it.name.startsWith("rmnet") }
            .sortedBy { if (it.name.startsWith("ap") || it.name.contains("swlan")) 0 else 1 }
            .flatMap { it.inetAddresses.toList() }
            .firstOrNull { it is Inet4Address && it.isSiteLocalAddress }
            ?.hostAddress
    } catch (_: Exception) { null }

    private fun SpannableStringBuilder.colored(t: String, color: Int) {
        val start = length
        append(t)
        setSpan(ForegroundColorSpan(color), start, length, Spanned.SPAN_EXCLUSIVE_EXCLUSIVE)
    }

    private fun rate(bps: Double): String = when {
        bps >= 1_048_576 -> String.format("%.1f MB/s", bps / 1_048_576)
        bps >= 1024 -> String.format("%.0f KB/s", bps / 1024)
        else -> String.format("%.0f B/s", bps.coerceAtLeast(0.0))
    }
}
