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
import com.agentharbor.terminal.core.LinkState
import com.agentharbor.terminal.core.ListenGate

/**
 * The persistent Home activity: applies the Device Owner's plan, enters Lock
 * Task, and starts the microphone service while it is visible (Android 14+
 * allows a microphone foreground service to start only from a visible app).
 * While the service's link waits for a pairing, it shows the code with the
 * screen on; the service brings it up, waking the screen, when a code appears.
 */
class HomeActivity : Activity() {
    companion object {
        /** Set by the service when Home comes up to show a pairing code: the screen turns on. */
        const val EXTRA_WAKE = "wake"
    }

    private lateinit var status: TextView
    private val screenOff = Runnable { DevicePolicyApplier(this).screenOff() }

    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)
        // A near-black screen with dim text: the screen stays on while plugged
        // in, and an OLED that shows a bright, static image for weeks heats
        // the phone and burns in.
        status = TextView(this).apply {
            textSize = 22f
            setPadding(48, 48, 48, 48)
            setTextColor(0xFF5A5A5A.toInt())
            setBackgroundColor(0xFF000000.toInt())
        }
        setContentView(status)
        window.decorView.setBackgroundColor(0xFF000000.toInt())
        actionBar?.hide()
        DevicePolicyApplier(this).apply(DevicePolicyPlan.forTerminal(packageName))
    }

    override fun onNewIntent(intent: Intent) {
        super.onNewIntent(intent)
        setIntent(intent)
    }

    override fun onResume() {
        super.onResume()
        // A screen-off still pending from an earlier resume must not hide a code shown now.
        status.removeCallbacks(screenOff)
        setTurnScreenOn(intent?.getBooleanExtra(EXTRA_WAKE, false) == true)
        val policy = DevicePolicyApplier(this)
        if (policy.isDeviceOwner) startLockTask()
        val prefs = TerminalPrefs(this)
        if (intent?.hasExtra("capture_enabled") == true) {
            prefs.captureEnabled = intent.getBooleanExtra("capture_enabled", false)
        }
        val hub = prefs.hub
        val link = MicService.linkState
        val code = (link as? LinkState.Pairing)?.code
        when (BootPolicy.onHomeResumed(MicService.running, hubSet = hub != null, captureEnabled = prefs.captureEnabled, pairingCode = code)) {
            HomeAction.START_MIC_SERVICE_THEN_SCREEN_OFF -> {
                startForegroundService(Intent(this, MicService::class.java))
                // Give the service a moment to reach the foreground while Home
                // is still visible, then turn the screen off.
                status.postDelayed(screenOff, 3_000)
            }
            HomeAction.SCREEN_OFF -> status.postDelayed(screenOff, 10_000)
            HomeAction.SHOW_PAIRING -> {}
            HomeAction.NONE -> {}
        }
        val prefsForText = prefs
        status.text = buildString {
            appendLine("Agent Harbor Terminal")
            appendLine(if (policy.isDeviceOwner) "Device Owner: yes" else "Device Owner: no")
            val refused = ListenGate.cannotListen(prefsForText.hubOrigin)
            appendLine(
                when {
                    hub != null -> "Hub: ${hub.origin}"
                    refused != null -> "Hub refused: $refused"
                    else -> "No hub is set"
                },
            )
            when (link) {
                is LinkState.Pairing -> appendLine("Pairing code: ${link.code}\nType it on a trusted device to pair this phone.")
                is LinkState.Paired -> appendLine("Paired as ${link.endpointId}")
                is LinkState.Unreachable -> appendLine("The hub cannot be reached; retrying")
                is LinkState.Refused -> appendLine("The hub refused this phone: ${link.message}")
                is LinkState.KeyUnavailable -> appendLine("The endpoint key cannot be used: ${link.reason}")
                else -> {}
            }
            append(if (MicService.running) "Listening" else if (prefsForText.captureEnabled) "Starting to listen" else "Not listening")
        }
    }
}
