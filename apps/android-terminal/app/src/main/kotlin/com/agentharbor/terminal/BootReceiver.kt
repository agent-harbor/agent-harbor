// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

package com.agentharbor.terminal

import android.content.BroadcastReceiver
import android.content.Context
import android.content.Intent
import com.agentharbor.terminal.core.BootAction
import com.agentharbor.terminal.core.BootPolicy

/**
 * At boot, only Home is brought up (the persistent Home activity usually is
 * already); the microphone service is started by Home, never from here
 * (core.BootPolicy).
 */
class BootReceiver : BroadcastReceiver() {
    override fun onReceive(context: Context, intent: Intent) {
        if (intent.action != Intent.ACTION_BOOT_COMPLETED) return
        when (BootPolicy.onBootCompleted()) {
            BootAction.LAUNCH_HOME -> context.startActivity(
                Intent(context, HomeActivity::class.java).addFlags(Intent.FLAG_ACTIVITY_NEW_TASK),
            )
        }
    }
}
