// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

package com.agentharbor.terminal.core

// Tests of the terminal's decisions (specs/Phone-PWA.md § The Terminal App;
// plan PHN-T1/PHN-T2). These are plain JVM tests of plain Kotlin: no Android
// API is involved, so nothing is mocked. The Android layer that applies these
// decisions is verified on the pilot phone (phn_t1_terminal_on_device).

import kotlin.test.Test
import kotlin.test.assertEquals
import kotlin.test.assertFailsWith
import kotlin.test.assertFalse
import kotlin.test.assertTrue

class HubConfigTest {
    @Test
    fun `accepts an https hub and normalises it to an origin`() {
        assertEquals("https://hub.example.com", HubConfig.parse("https://hub.example.com/").origin)
        assertEquals("https://hub.example.com:8443", HubConfig.parse(" https://hub.example.com:8443 ").origin)
    }

    @Test
    fun `accepts plain http only on loopback, for the development loop`() {
        assertEquals("http://localhost:18443", HubConfig.parse("http://localhost:18443").origin)
        assertEquals("http://127.0.0.1:18443", HubConfig.parse("http://127.0.0.1:18443").origin)
        assertFailsWith<IllegalArgumentException> { HubConfig.parse("http://hub.example.com") }
    }

    @Test
    fun `refuses anything that is not an origin`() {
        for (bad in listOf("", "hub.example.com", "ftp://hub.example.com", "https://", "https://hub.example.com/path", "https://u:p@hub.example.com")) {
            assertFailsWith<IllegalArgumentException>(bad) { HubConfig.parse(bad) }
        }
    }
}

class DevicePolicyPlanTest {
    @Test
    fun `the plan holds every policy the spec requires`() {
        val plan = DevicePolicyPlan.forTerminal(packageName = "com.agentharbor.terminal")
        assertEquals(listOf("com.agentharbor.terminal"), plan.lockTaskPackages)
        assertTrue(plan.persistentHomeActivity)
        // The screen is off unless needed (operator, 2026-11-29): no stay-on,
        // and a short timeout after any wake.
        assertFalse(plan.stayOnWhilePluggedIn)
        assertEquals(15_000, plan.screenOffTimeoutMs)
        assertTrue(plan.ignoreBatteryOptimizations)
        assertTrue("no_safe_boot" in plan.userRestrictions)
        assertTrue("no_factory_reset" in plan.userRestrictions)
        // Android 9+: the system restarts a crashed app instead of a dialog.
        assertTrue("no_system_error_dialogs" in plan.userRestrictions)
        // Updates install only in a nightly window (minutes after midnight).
        assertEquals(UpdateWindow(startMinute = 3 * 60, endMinute = 5 * 60), plan.updateWindow)
        // Lock Task keeps only the power menu, so a person can still turn it off.
        assertEquals(setOf(LockTaskFeature.GLOBAL_ACTIONS), plan.lockTaskFeatures)
    }
}

class BootPolicyTest {
    @Test
    fun `the microphone service is never started from the boot broadcast`() {
        // Android 14+ forbids it; before 14 it would start without audio.
        assertEquals(BootAction.LAUNCH_HOME, BootPolicy.onBootCompleted())
    }

    @Test
    fun `the visible home activity starts the microphone service and then turns the screen off`() {
        assertEquals(
            HomeAction.START_MIC_SERVICE_THEN_SCREEN_OFF,
            BootPolicy.onHomeResumed(micServiceRunning = false, hubSet = true, captureEnabled = true),
        )
        // Local listening (no hub yet) is allowed when capture is enabled.
        assertEquals(
            HomeAction.START_MIC_SERVICE_THEN_SCREEN_OFF,
            BootPolicy.onHomeResumed(micServiceRunning = false, hubSet = false, captureEnabled = true),
        )
        // Already listening: the screen goes off again after a wake.
        assertEquals(HomeAction.SCREEN_OFF, BootPolicy.onHomeResumed(micServiceRunning = true, hubSet = true, captureEnabled = true))
    }

    @Test
    fun `without capture the screen shows what is needed`() {
        // Not paired and capture off: the pairing screen stays on.
        assertEquals(HomeAction.SHOW_PAIRING, BootPolicy.onHomeResumed(micServiceRunning = false, hubSet = false, captureEnabled = false))
    }

    @Test
    fun `a terminal with a hub runs its service, and keeps the screen on while a code waits`() {
        // A hub is set: the service starts while Home is visible, so its link can pair and beat.
        assertEquals(
            HomeAction.START_MIC_SERVICE_THEN_SCREEN_OFF,
            BootPolicy.onHomeResumed(micServiceRunning = false, hubSet = true, captureEnabled = false),
        )
        // The link shows a code: the screen stays on with it.
        assertEquals(
            HomeAction.SHOW_PAIRING,
            BootPolicy.onHomeResumed(micServiceRunning = true, hubSet = true, captureEnabled = false, pairingCode = "042817"),
        )
        // Paired: the screen goes off again.
        assertEquals(HomeAction.SCREEN_OFF, BootPolicy.onHomeResumed(micServiceRunning = true, hubSet = true, captureEnabled = false))
    }
}

class WatchdogTest {
    private val limits = WatchdogLimits(noFramesSeconds = 30, flatLevelSeconds = 600, flatLevelRms = 0.0005)

    @Test
    fun `frames that stop restart the pipeline`() {
        val w = Watchdog(limits)
        w.onFrames(nowSeconds = 0, rms = 0.01)
        assertEquals(Verdict.OK, w.check(nowSeconds = 29))
        assertEquals(Verdict.RESTART_PIPELINE, w.check(nowSeconds = 31))
    }

    @Test
    fun `a level that stays flat is deaf and restarts the pipeline`() {
        val w = Watchdog(limits)
        for (t in 0..700 step 10) w.onFrames(nowSeconds = t.toLong(), rms = 0.0)
        assertEquals(Verdict.RESTART_PIPELINE, w.check(nowSeconds = 701))
        assertTrue(w.isDeaf(nowSeconds = 701))
    }

    @Test
    fun `a quiet room with some sound is not deaf`() {
        val w = Watchdog(limits)
        for (t in 0..700 step 10) w.onFrames(nowSeconds = t.toLong(), rms = if (t % 100 == 0) 0.002 else 0.0001)
        assertEquals(Verdict.OK, w.check(nowSeconds = 701))
        assertFalse(w.isDeaf(nowSeconds = 701))
    }

    @Test
    fun `the terminal restarts a flat microphone before the hub's deaf alert`() {
        // Phone-PWA.md § The Terminal App: 3 minutes, under Voice-Apps.md's 5-minute deaf alert.
        val terminal = WatchdogLimits.forTerminal()
        assertEquals(30L, terminal.noFramesSeconds)
        assertEquals(180L, terminal.flatLevelSeconds)
        assertTrue(terminal.flatLevelSeconds < 5 * 60)
        val w = Watchdog(terminal)
        for (t in 0..170 step 10) w.onFrames(nowSeconds = t.toLong(), rms = 0.0)
        assertEquals(Verdict.OK, w.check(nowSeconds = 175))
        for (t in 180..190 step 10) w.onFrames(nowSeconds = t.toLong(), rms = 0.0)
        assertEquals(Verdict.RESTART_PIPELINE, w.check(nowSeconds = 190))
    }

    @Test
    fun `a restart resets the clocks`() {
        val w = Watchdog(limits)
        w.onFrames(nowSeconds = 0, rms = 0.01)
        assertEquals(Verdict.RESTART_PIPELINE, w.check(nowSeconds = 40))
        w.onPipelineRestarted(nowSeconds = 40)
        assertEquals(Verdict.OK, w.check(nowSeconds = 60))
    }
}

class HeartbeatTest {
    @Test
    fun `the heartbeat carries what the hub alerts on`() {
        val hb = Heartbeat(
            uptimeSeconds = 3600, appVersion = "0.1.0", framesProcessed = 180_000, levelP90 = 0.004,
            lastWakeEpochSeconds = null, wifiRssi = -61, batteryPercent = 80, batteryTempCelsius = 34.8,
            charging = ChargingState.HELD_BY_CAP, capHolding = true,
        )
        val json = hb.toJson()
        for (key in listOf("uptime_s", "app_version", "frames", "level_p90", "last_wake", "wifi_rssi", "battery_pct", "battery_temp_c", "charging", "cap_holding")) {
            assertTrue("\"$key\"" in json, "missing $key in $json")
        }
        assertTrue("\"charging\":\"held_by_cap\"" in json)
        assertTrue("\"last_wake\":null" in json)
    }

    @Test
    fun `charging state is derived from Android's battery fields`() {
        // BatteryManager: status 2 charging, 3 discharging, 4 not charging, 5 full.
        assertEquals(ChargingState.CHARGING, ChargingState.from(pluggedIn = true, status = 2, level = 60))
        assertEquals(ChargingState.HELD_BY_CAP, ChargingState.from(pluggedIn = true, status = 4, level = 80))
        assertEquals(ChargingState.FULL, ChargingState.from(pluggedIn = true, status = 5, level = 100))
        // Unplugged, or the charger lost power: the hub's "not charging" alert.
        assertEquals(ChargingState.ON_BATTERY, ChargingState.from(pluggedIn = false, status = 3, level = 79))
    }
}
