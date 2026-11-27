// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

package com.agentharbor.terminal

import android.app.Notification
import android.app.NotificationChannel
import android.app.NotificationManager
import android.app.Service
import android.content.Intent
import android.content.pm.ServiceInfo
import android.os.IBinder

/**
 * The microphone foreground service (type `microphone`). It holds the
 * foreground slot and the persistent "listening" notification. Audio capture
 * (VAD, rolling buffer, spotter; Voice-Apps § The Trigger Pipeline) and the
 * watchdog that restarts it (core.Watchdog) come with pairing, in PHN-T1's
 * next step; until a hub is paired and capture is enabled, nothing is
 * recorded. Automated runs never open the microphone.
 */
class MicService : Service() {
    companion object {
        @Volatile
        var running = false
            private set
        private const val CHANNEL = "listening"
    }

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
    }

    override fun onStartCommand(intent: Intent?, flags: Int, startId: Int): Int = START_STICKY

    override fun onDestroy() {
        running = false
        super.onDestroy()
    }

    override fun onBind(intent: Intent?): IBinder? = null
}
