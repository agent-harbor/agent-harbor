// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

package com.agentharbor.terminal

import android.content.Context
import com.agentharbor.terminal.core.HubConfig

/**
 * The terminal's settings, in device-protected storage so they are readable
 * before the first unlock (the phone has no lock screen, but direct boot may
 * still run first). Holds the hub origin only; the endpoint key comes with
 * pairing (Voice-Apps § Pairing).
 */
class TerminalPrefs(context: Context) {
    private val prefs = context.createDeviceProtectedStorageContext()
        .getSharedPreferences("terminal", Context.MODE_PRIVATE)

    var hub: HubConfig?
        get() = prefs.getString("hub_origin", null)?.let { runCatching { HubConfig.parse(it) }.getOrNull() }
        set(value) = prefs.edit().putString("hub_origin", value?.origin).apply()
}
