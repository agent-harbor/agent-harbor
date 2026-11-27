// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

package com.agentharbor.terminal

import android.app.Activity
import android.content.Intent
import android.os.Bundle
import android.widget.TextView
import com.agentharbor.terminal.core.BootPolicy
import com.agentharbor.terminal.core.DevicePolicyPlan
import com.agentharbor.terminal.core.HomeAction

/**
 * The persistent Home activity: applies the Device Owner's plan, enters Lock
 * Task, and starts the microphone service while it is visible (Android 14+
 * allows a microphone foreground service to start only from a visible app).
 */
class HomeActivity : Activity() {
    private lateinit var status: TextView

    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)
        status = TextView(this).apply { textSize = 22f; setPadding(48, 48, 48, 48) }
        setContentView(status)
        DevicePolicyApplier(this).apply(DevicePolicyPlan.forTerminal(packageName))
    }

    override fun onResume() {
        super.onResume()
        val policy = DevicePolicyApplier(this)
        if (policy.isDeviceOwner) startLockTask()
        val hub = TerminalPrefs(this).hub
        when (BootPolicy.onHomeResumed(micServiceRunning = MicService.running, hubPaired = hub != null)) {
            HomeAction.START_MIC_SERVICE -> startForegroundService(Intent(this, MicService::class.java))
            HomeAction.SHOW_PAIRING -> {}
            HomeAction.NONE -> {}
        }
        status.text = buildString {
            appendLine("Agent Harbor Terminal")
            appendLine(if (policy.isDeviceOwner) "Device Owner: yes" else "Device Owner: no")
            appendLine(if (hub != null) "Hub: ${hub.origin}" else "Not paired with a hub")
            append(if (MicService.running) "Listening" else "Not listening")
        }
    }
}
