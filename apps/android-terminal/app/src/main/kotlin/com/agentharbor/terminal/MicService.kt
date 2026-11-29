// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

package com.agentharbor.terminal

import android.app.Notification
import android.app.NotificationChannel
import android.app.NotificationManager
import android.app.Service
import android.content.Intent
import android.content.IntentFilter
import android.content.pm.ServiceInfo
import android.media.AudioFormat
import android.media.AudioRecord
import android.media.MediaRecorder
import android.net.wifi.WifiManager
import android.os.BatteryManager
import android.os.IBinder
import android.os.PowerManager
import android.os.SystemClock
import android.util.Log
import com.agentharbor.terminal.core.ChargingState
import com.agentharbor.terminal.core.Heartbeat
import com.agentharbor.terminal.core.Verdict
import com.agentharbor.terminal.core.Watchdog
import com.agentharbor.terminal.core.WatchdogLimits
import kotlin.math.sqrt

/**
 * The microphone foreground service (type `microphone`). Started by Home while
 * it is visible; it then keeps capturing with the screen off, holding a partial
 * wake lock so the CPU keeps running.
 *
 * Capture is local: 16 kHz mono PCM is read into memory, reduced to a level
 * (RMS) and a frame count, and discarded. Nothing is stored or sent; the
 * trigger pipeline that would use the audio (Voice-Apps § The Trigger
 * Pipeline) and pairing come later. The level feeds the watchdog (core), which
 * restarts the recorder when frames stop or the level stays flat, and the
 * heartbeat, logged every 30 s under the tag `ahterm`.
 */
class MicService : Service() {
    companion object {
        @Volatile
        var running = false
            private set
        private const val CHANNEL = "listening"
        private const val TAG = "ahterm"
        private const val SAMPLE_RATE = 16_000
        private const val FRAME_SAMPLES = 320 // 20 ms
    }

    private val limits = WatchdogLimits(noFramesSeconds = 30, flatLevelSeconds = 600, flatLevelRms = 0.0005)
    private lateinit var watchdog: Watchdog
    private var wakeLock: PowerManager.WakeLock? = null
    private var worker: Thread? = null
    @Volatile private var stop = false
    private val startedAt = SystemClock.elapsedRealtime()
    @Volatile private var frames = 0L
    private val recentLevels = ArrayDeque<Double>()

    override fun onCreate() {
        super.onCreate()
        val nm = getSystemService(NotificationManager::class.java)
        nm.createNotificationChannel(NotificationChannel(CHANNEL, "Listening", NotificationManager.IMPORTANCE_LOW))
        val notification = Notification.Builder(this, CHANNEL)
            .setContentTitle("Agent Harbor Terminal")
            .setContentText("Listening for its voice apps")
            .setSmallIcon(android.R.drawable.ic_btn_speak_now)
            .setOngoing(true)
            .build()
        startForeground(1, notification, ServiceInfo.FOREGROUND_SERVICE_TYPE_MICROPHONE)
        running = true
        watchdog = Watchdog(limits)
        wakeLock = getSystemService(PowerManager::class.java)
            .newWakeLock(PowerManager.PARTIAL_WAKE_LOCK, "ahterm:listening")
            .apply { setReferenceCounted(false); acquire() }
        stop = false
        worker = Thread(::captureLoop, "ahterm-capture").apply { start() }
    }

    override fun onStartCommand(intent: Intent?, flags: Int, startId: Int): Int = START_STICKY

    override fun onDestroy() {
        stop = true
        worker?.join(2_000)
        wakeLock?.release()
        running = false
        super.onDestroy()
    }

    override fun onBind(intent: Intent?): IBinder? = null

    private fun nowSeconds() = (SystemClock.elapsedRealtime() - startedAt) / 1000

    private fun openRecorder(): AudioRecord {
        val min = AudioRecord.getMinBufferSize(SAMPLE_RATE, AudioFormat.CHANNEL_IN_MONO, AudioFormat.ENCODING_PCM_16BIT)
        return AudioRecord(
            MediaRecorder.AudioSource.VOICE_RECOGNITION, SAMPLE_RATE,
            AudioFormat.CHANNEL_IN_MONO, AudioFormat.ENCODING_PCM_16BIT, maxOf(min, FRAME_SAMPLES * 2 * 10),
        ).also { it.startRecording() }
    }

    private fun captureLoop() {
        val buf = ShortArray(FRAME_SAMPLES)
        var recorder = openRecorder()
        var restarts = 0
        var nextBeat = nowSeconds() + 30
        watchdog.onPipelineRestarted(nowSeconds())
        while (!stop) {
            val n = recorder.read(buf, 0, buf.size)
            val now = nowSeconds()
            if (n > 0) {
                var sum = 0.0
                for (i in 0 until n) {
                    val v = buf[i] / 32768.0
                    sum += v * v
                }
                val rms = sqrt(sum / n)
                frames++
                watchdog.onFrames(now, rms)
                synchronized(recentLevels) {
                    recentLevels.addLast(rms)
                    if (recentLevels.size > 1500) recentLevels.removeFirst() // the last 30 s
                }
            }
            if (watchdog.check(now) == Verdict.RESTART_PIPELINE) {
                Log.w(TAG, "watchdog: restarting the audio pipeline (deaf=${watchdog.isDeaf(now)})")
                recorder.stop(); recorder.release()
                recorder = openRecorder()
                restarts++
                watchdog.onPipelineRestarted(now)
            }
            if (now >= nextBeat) {
                Log.i(TAG, "heartbeat ${heartbeat(now).toJson().dropLast(1)},\"restarts\":$restarts,\"screen_on\":${screenOn()}}")
                nextBeat = now + 30
            }
        }
        recorder.stop()
        recorder.release()
    }

    private fun screenOn() = getSystemService(PowerManager::class.java).isInteractive

    private fun heartbeat(now: Long): Heartbeat {
        val battery = registerReceiver(null, IntentFilter(Intent.ACTION_BATTERY_CHANGED))
        val level = battery?.getIntExtra(BatteryManager.EXTRA_LEVEL, -1) ?: -1
        val status = battery?.getIntExtra(BatteryManager.EXTRA_STATUS, -1) ?: -1
        val plugged = (battery?.getIntExtra(BatteryManager.EXTRA_PLUGGED, 0) ?: 0) != 0
        val temp = (battery?.getIntExtra(BatteryManager.EXTRA_TEMPERATURE, 0) ?: 0) / 10.0
        val p90 = synchronized(recentLevels) {
            if (recentLevels.isEmpty()) 0.0 else recentLevels.sorted()[((recentLevels.size - 1) * 9) / 10]
        }
        @Suppress("DEPRECATION")
        val rssi = runCatching { getSystemService(WifiManager::class.java).connectionInfo.rssi }.getOrNull()
        val charging = ChargingState.from(pluggedIn = plugged, status = status, level = level)
        return Heartbeat(
            uptimeSeconds = now, appVersion = "0.1.0", framesProcessed = frames, levelP90 = p90,
            lastWakeEpochSeconds = null, wifiRssi = rssi, batteryPercent = level, batteryTempCelsius = temp,
            charging = charging, capHolding = charging == ChargingState.HELD_BY_CAP,
        )
    }
}
