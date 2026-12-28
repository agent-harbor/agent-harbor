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
import com.agentharbor.terminal.core.EndpointBeat
import com.agentharbor.terminal.core.EnergyVad
import com.agentharbor.terminal.core.ListenAction
import com.agentharbor.terminal.core.ListenGate
import com.agentharbor.terminal.core.ListenState
import com.agentharbor.terminal.core.ListenerSupervisor
import com.agentharbor.terminal.core.ListeningReport

/**
 * The microphone foreground service (type `microphone`). Started by Home while
 * it is visible; it then keeps capturing with the screen off, holding a partial
 * wake lock so the CPU keeps running.
 *
 * Capture is local: 16 kHz mono PCM is read into memory, reduced to a level
 * (RMS) and a frame count, and discarded. Nothing is stored or sent; the
 * trigger pipeline that would use the audio (Voice-Apps § The Trigger
 * Pipeline) and pairing come later. The level feeds the listener supervisor
 * (core), whose self-test restarts the recorder when frames stop or the level
 * stays flat, and which retries a recorder that cannot be opened and reports
 * that it cannot listen (Phone-PWA.md § The Terminal App, "The self-test";
 * Voice-Apps.md § Health). Every 30 s it builds the heartbeat body
 * (EndpointBeat) and logs it under the tag `ahterm`; sending it needs the
 * endpoint id and key that pairing will store, which the app does not hold yet.
 * A stored hub that [ListenGate] refuses (plain http) keeps the microphone
 * closed, and the beat says `off` and why.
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

    private val supervisor = ListenerSupervisor()
    private var refusedBy: String? = null
    private var wakeLock: PowerManager.WakeLock? = null
    private var worker: Thread? = null
    @Volatile private var stop = false
    private val startedAt = SystemClock.elapsedRealtime()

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
        refusedBy = ListenGate.cannotListen(TerminalPrefs(this).hubOrigin)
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

    /** A recording recorder, or the reason it could not be opened (the microphone held elsewhere, a missing permission). */
    private fun openRecorder(): Result<AudioRecord> = runCatching {
        val min = AudioRecord.getMinBufferSize(SAMPLE_RATE, AudioFormat.CHANNEL_IN_MONO, AudioFormat.ENCODING_PCM_16BIT)
        val r = AudioRecord(
            MediaRecorder.AudioSource.VOICE_RECOGNITION, SAMPLE_RATE,
            AudioFormat.CHANNEL_IN_MONO, AudioFormat.ENCODING_PCM_16BIT, maxOf(min, FRAME_SAMPLES * 2 * 10),
        )
        if (r.state != AudioRecord.STATE_INITIALIZED) {
            r.release()
            error("the recorder could not be initialised")
        }
        r.startRecording()
        if (r.recordingState != AudioRecord.RECORDSTATE_RECORDING) {
            r.release()
            error("the recorder did not start: the microphone may be held by another app")
        }
        r
    }

    private fun close(r: AudioRecord?) {
        if (r == null) return
        runCatching { r.stop() }
        r.release()
    }

    /** Opens a recorder and tells the supervisor how it went. */
    private fun start(now: Long): AudioRecord? = openRecorder().fold(
        onSuccess = { supervisor.onPipelineStarted(now); it },
        onFailure = {
            Log.w(TAG, "listener: ${it.message}")
            supervisor.onRecorderFailed(now, it.message ?: "the recorder could not be opened")
            null
        },
    )

    private fun captureLoop() {
        val buf = ShortArray(FRAME_SAMPLES)
        refusedBy?.let { reason ->
            Log.w(TAG, "listener: not listening: $reason")
            beatOnly()
            return
        }
        var recorder = start(nowSeconds())
        var nextTick = nowSeconds() + 1
        var nextBeat = nowSeconds() + 30
        while (!stop) {
            val r = recorder
            if (r == null) {
                Thread.sleep(200)
            } else {
                val n = r.read(buf, 0, buf.size)
                val now = nowSeconds()
                if (n > 0) {
                    supervisor.onFrame(now, EnergyVad.rms(if (n == buf.size) buf else buf.copyOf(n)))
                } else if (n < 0) {
                    // AudioRecord.ERROR_* (a dead or invalid recorder): close it; the supervisor retries.
                    Log.w(TAG, "listener: read failed ($n)")
                    close(r)
                    recorder = null
                    supervisor.onRecorderFailed(now, "the recorder stopped delivering audio (error $n)")
                }
            }
            val now = nowSeconds()
            if (now >= nextTick) {
                nextTick = now + 1
                if (supervisor.tick(now) == ListenAction.RESTART_PIPELINE) {
                    Log.w(TAG, "listener: restarting the audio pipeline (${supervisor.state})")
                    close(recorder)
                    recorder = start(now)
                }
            }
            if (now >= nextBeat) {
                logBeat(supervisor.report())
                nextBeat = now + 30
            }
        }
        close(recorder)
    }

    /** The refused-hub loop: no microphone, a beat every 30 s saying why. */
    private fun beatOnly() {
        var nextBeat = nowSeconds()
        while (!stop) {
            if (nowSeconds() >= nextBeat) {
                logBeat(supervisor.report())
                nextBeat = nowSeconds() + 30
            }
            Thread.sleep(500)
        }
    }

    private fun logBeat(report: ListeningReport) {
        Log.i(TAG, "heartbeat ${beat(report).toJson()} screen_on=${screenOn()}")
    }

    private fun screenOn() = getSystemService(PowerManager::class.java).isInteractive

    private fun beat(report: ListeningReport): EndpointBeat {
        val battery = registerReceiver(null, IntentFilter(Intent.ACTION_BATTERY_CHANGED))
        val level = battery?.getIntExtra(BatteryManager.EXTRA_LEVEL, -1) ?: -1
        val status = battery?.getIntExtra(BatteryManager.EXTRA_STATUS, -1) ?: -1
        val plugged = (battery?.getIntExtra(BatteryManager.EXTRA_PLUGGED, 0) ?: 0) != 0
        // Tenths of a degree; absent when the broadcast carries none.
        val temp = battery?.takeIf { it.hasExtra(BatteryManager.EXTRA_TEMPERATURE) }
            ?.getIntExtra(BatteryManager.EXTRA_TEMPERATURE, 0)?.div(10.0)
        @Suppress("DEPRECATION")
        val rssi = runCatching { getSystemService(WifiManager::class.java).connectionInfo.rssi }.getOrNull()
        val charging = ChargingState.from(pluggedIn = plugged, status = status, level = level)
        return EndpointBeat.from(
            // Since boot, so the hub sees a reboot as uptime starting again.
            uptimeSecs = SystemClock.elapsedRealtime() / 1000,
            report = report,
            sessionHoldsMic = supervisor.state == ListenState.HandedToSession,
            // No spotter yet (it waits on VA-P1), so there is no hit to report.
            lastSpotterHit = null,
            rssiDbm = rssi,
            batteryPct = level.takeIf { it in 0..100 },
            temperatureC = temp,
            charging = charging.takeIf { battery != null },
            // Sent from the sender's log once a sender exists (see the class comment).
            powerLog = emptyList(),
            refusedBy = refusedBy,
        )
    }
}
