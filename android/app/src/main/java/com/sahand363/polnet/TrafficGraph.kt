package com.sahand363.polnet

import android.content.Context
import android.graphics.Canvas
import android.graphics.Paint
import android.graphics.Path
import android.util.TypedValue
import android.view.View

/**
 * Live traffic graph for the last minute: download in green, upload in red,
 * each line with its area filled underneath. One sample per second via [push].
 */
class TrafficGraph(context: Context) : View(context) {

    companion object {
        const val SAMPLES = 60
        val DOWN = 0xFF34D399.toInt()
        val UP = 0xFFF87171.toInt()
        private const val MIN_SCALE = 16.0 * 1024 // never zoom in past 16 KB/s
    }

    private val down = DoubleArray(SAMPLES)
    private val up = DoubleArray(SAMPLES)
    private var count = 0

    private fun px(dp: Float) = TypedValue.applyDimension(TypedValue.COMPLEX_UNIT_DIP, dp, resources.displayMetrics)

    private val line = Paint(Paint.ANTI_ALIAS_FLAG).apply {
        style = Paint.Style.STROKE
        strokeWidth = px(1.8f)
        strokeJoin = Paint.Join.ROUND
    }
    private val fill = Paint(Paint.ANTI_ALIAS_FLAG).apply { style = Paint.Style.FILL }
    private val grid = Paint().apply { color = 0x14FFFFFF; strokeWidth = px(1f) }
    private val label = Paint(Paint.ANTI_ALIAS_FLAG).apply {
        color = 0xFF8A8F9C.toInt()
        textSize = TypedValue.applyDimension(TypedValue.COMPLEX_UNIT_SP, 10f, resources.displayMetrics)
    }

    /** Adds one second of traffic (bytes per second) and redraws. */
    fun push(downBps: Double, upBps: Double) {
        System.arraycopy(down, 1, down, 0, SAMPLES - 1)
        System.arraycopy(up, 1, up, 0, SAMPLES - 1)
        down[SAMPLES - 1] = downBps.coerceAtLeast(0.0)
        up[SAMPLES - 1] = upBps.coerceAtLeast(0.0)
        if (count < SAMPLES) count++
        invalidate()
    }

    override fun onDraw(canvas: Canvas) {
        val w = width.toFloat()
        val h = height.toFloat()
        val top = label.textSize + px(4f)
        for (k in 1..3) {
            val y = top + (h - top) * k / 4f
            canvas.drawLine(0f, y, w, y, grid)
        }
        var max = MIN_SCALE
        for (i in SAMPLES - count until SAMPLES) max = maxOf(max, down[i], up[i])
        canvas.drawText("max ${rate(max)}", 0f, label.textSize, label)
        if (count < 2) return

        val step = w / (SAMPLES - 1)
        fun y(v: Double) = (h - (v / max) * (h - top)).toFloat()
        for ((data, color) in listOf(down to DOWN, up to UP)) {
            val path = Path()
            val first = SAMPLES - count
            path.moveTo(first * step, y(data[first]))
            for (i in first + 1 until SAMPLES) path.lineTo(i * step, y(data[i]))
            val area = Path(path).apply {
                lineTo((SAMPLES - 1) * step, h)
                lineTo(first * step, h)
                close()
            }
            fill.color = (color and 0x00FFFFFF) or 0x30000000
            canvas.drawPath(area, fill)
            line.color = color
            canvas.drawPath(path, line)
        }
    }

    private fun rate(bps: Double): String = when {
        bps >= 1_048_576 -> String.format("%.1f MB/s", bps / 1_048_576)
        bps >= 1024 -> String.format("%.0f KB/s", bps / 1024)
        else -> String.format("%.0f B/s", bps)
    }
}
