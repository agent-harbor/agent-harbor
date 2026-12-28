// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

package com.agentharbor.terminal

import android.content.Context
import com.agentharbor.terminal.core.HubConfig
import com.agentharbor.terminal.core.LinkStore

/**
 * The terminal's settings, in device-protected storage so they are readable
 * before the first unlock (the phone has no lock screen, but direct boot may
 * still run first). Holds the hub origin and, once paired, the endpoint id
 * (the link's store); the endpoint key is kept apart (AndroidKeys).
 */
class TerminalPrefs(context: Context) : LinkStore {
    private val prefs = context.createDeviceProtectedStorageContext()
        .getSharedPreferences("terminal", Context.MODE_PRIVATE)

    /**
     * Local listening without a hub (the pilot; operator, 2026-11-29): audio is
     * read into memory and reduced to a level for the watchdog and heartbeat;
     * nothing is stored or sent. Set over adb:
     * `am start -n com.agentharbor.terminal/.HomeActivity --ez capture_enabled true`.
     */
    var captureEnabled: Boolean
        get() = prefs.getBoolean("capture_enabled", false)
        set(value) = prefs.edit().putBoolean("capture_enabled", value).apply()

    /** The hub origin as stored, valid or not: ListenGate says why a stored one is refused. */
    val hubOrigin: String?
        get() = prefs.getString("hub_origin", null)

    var hub: HubConfig?
        get() = prefs.getString("hub_origin", null)?.let { runCatching { HubConfig.parse(it) }.getOrNull() }
        set(value) = prefs.edit().putString("hub_origin", value?.origin).apply()

    /** Written synchronously: a pairing must survive a reboot right after it. */
    override var endpointId: String?
        get() = prefs.getString("endpoint_id", null)
        set(value) {
            prefs.edit().putString("endpoint_id", value).commit()
        }
}
