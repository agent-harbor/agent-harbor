// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

package com.agentharbor.terminal

import android.app.admin.DeviceAdminReceiver
import android.content.ComponentName
import android.content.Context

/**
 * The Device Owner admin. Provisioned over adb on a phone with no accounts:
 * `adb shell dpm set-device-owner com.agentharbor.terminal/.TerminalAdminReceiver`
 * (https://developer.android.com/work/dpc/dedicated-devices/cookbook).
 */
class TerminalAdminReceiver : DeviceAdminReceiver() {
    companion object {
        fun component(context: Context) = ComponentName(context, TerminalAdminReceiver::class.java)
    }
}
