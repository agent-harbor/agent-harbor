// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

// The terminal app's decisions, in plain Kotlin with no Android API, so they
// are unit-tested on the JVM (specs/Phone-PWA.md § The Terminal App). The
// Android layer (the `app` module) only applies them.

package com.agentharbor.terminal.core

import java.net.URI

/**
 * The hub this terminal pairs with. The hub is configurable (the operator's
 * decision of 2026-11-27): the URL is given at pairing. It must be an origin:
 * https, or plain http on loopback only, for the development loop, where
 * `adb reverse` puts the dev hub on the phone's localhost.
 */
data class HubConfig(val origin: String) {
    companion object {
        private val LOOPBACK = setOf("localhost", "127.0.0.1", "[::1]")

        fun parse(input: String): HubConfig {
            val text = input.trim().removeSuffix("/")
            val uri = try {
                URI(text)
            } catch (e: Exception) {
                throw IllegalArgumentException("not a URL: $input", e)
            }
            val scheme = uri.scheme?.lowercase()
            val host = uri.host?.lowercase()
            require(host != null && host.isNotEmpty()) { "no host in $input" }
            require(uri.rawUserInfo == null) { "credentials are not allowed in the hub URL" }
            require(uri.rawPath.isNullOrEmpty() && uri.rawQuery == null && uri.rawFragment == null) {
                "the hub URL must be an origin, without a path: $input"
            }
            when (scheme) {
                "https" -> {}
                "http" -> require(host in LOOPBACK) { "plain http is allowed only on loopback: $input" }
                else -> throw IllegalArgumentException("unsupported scheme in $input")
            }
            val port = if (uri.port == -1) "" else ":${uri.port}"
            return HubConfig("$scheme://$host$port")
        }
    }
}

/**
 * Whether the terminal may listen for the hub stored as [storedOrigin]: the
 * one gate (Voice-Apps.md § The Trigger Pipeline: an excerpt leaves only over
 * the paired, encrypted link; plain http only on the phone's own loopback).
 * Null means it may listen. Otherwise the result is why it does not, which
 * the heartbeat carries as `cannotListen` and Home shows. No hub stored at
 * all is the local pilot: it listens, and nothing leaves the phone.
 */
object ListenGate {
    const val NEEDS_HTTPS = "the hub is set over plain http: an excerpt goes only over an encrypted link, so the terminal needs an https hub"

    fun cannotListen(storedOrigin: String?): String? {
        if (storedOrigin == null) return null
        val refused = runCatching { HubConfig.parse(storedOrigin) }.exceptionOrNull() ?: return null
        // Refused only for being plain http: the same origin over https would do.
        val text = storedOrigin.trim()
        val overHttps = text.length > 7 && text.substring(0, 7).equals("http://", ignoreCase = true) &&
            runCatching { HubConfig.parse("https://" + text.substring(7)) }.isSuccess
        return if (overHttps) NEEDS_HTTPS else "the stored hub URL is not valid: ${refused.message}"
    }
}

/** A daily window, in minutes after local midnight, when system updates may install. */
data class UpdateWindow(val startMinute: Int, val endMinute: Int)

/** Lock Task features the terminal leaves enabled (DevicePolicyManager.LOCK_TASK_FEATURE_*). */
enum class LockTaskFeature { GLOBAL_ACTIONS }

/**
 * What the Device Owner sets up on the phone. One plan, so the Android layer
 * applies exactly what the spec lists and the test checks the list.
 */
data class DevicePolicyPlan(
    val lockTaskPackages: List<String>,
    val lockTaskFeatures: Set<LockTaskFeature>,
    val persistentHomeActivity: Boolean,
    val stayOnWhilePluggedIn: Boolean,
    /** The screen-off timeout after a wake (Settings.System.SCREEN_OFF_TIMEOUT). */
    val screenOffTimeoutMs: Int,
    val ignoreBatteryOptimizations: Boolean,
    /** UserManager restriction keys (e.g. `no_safe_boot` = DISALLOW_SAFE_BOOT). */
    val userRestrictions: Set<String>,
    val updateWindow: UpdateWindow,
) {
    companion object {
        fun forTerminal(packageName: String) = DevicePolicyPlan(
            lockTaskPackages = listOf(packageName),
            // Only the power menu: a person can still switch the phone off.
            lockTaskFeatures = setOf(LockTaskFeature.GLOBAL_ACTIONS),
            persistentHomeActivity = true,
            // The screen is off unless needed (operator, 2026-11-29): a
            // phone that listens for weeks must not keep its OLED lit.
            stayOnWhilePluggedIn = false,
            screenOffTimeoutMs = 15_000,
            ignoreBatteryOptimizations = true,
            userRestrictions = setOf("no_safe_boot", "no_factory_reset", "no_system_error_dialogs"),
            updateWindow = UpdateWindow(startMinute = 3 * 60, endMinute = 5 * 60),
        )
    }
}

enum class BootAction { LAUNCH_HOME }
enum class HomeAction { NONE, START_MIC_SERVICE_THEN_SCREEN_OFF, SCREEN_OFF, SHOW_PAIRING }

/**
 * The boot path. Android 14+ refuses a microphone foreground service started
 * from BOOT_COMPLETED, and before 14 one started from the background gets no
 * audio (https://developer.android.com/develop/background-work/services/fgs/restrictions-bg-start).
 * So boot only brings up the Home activity, which is visible, and the Home
 * activity starts the service.
 */
object BootPolicy {
    fun onBootCompleted(): BootAction = BootAction.LAUNCH_HOME

    /**
     * What Home does when it becomes visible. With a hub set, or capture
     * enabled for local listening, it starts the microphone service while
     * visible (the only moment Android 14+ allows it), then turns the screen
     * off; the service keeps capturing with the screen off, and its link pairs
     * and beats (Phone-PWA.md § The Terminal App, "Pairing on the phone",
     * Proposed). While a pairing code waits, the screen stays on and shows it.
     * With neither a hub nor capture, it shows that no hub is set.
     */
    fun onHomeResumed(
        micServiceRunning: Boolean,
        hubSet: Boolean,
        captureEnabled: Boolean,
        pairingCode: String? = null,
    ): HomeAction = when {
        (hubSet || captureEnabled) && !micServiceRunning -> HomeAction.START_MIC_SERVICE_THEN_SCREEN_OFF
        pairingCode != null -> HomeAction.SHOW_PAIRING
        micServiceRunning -> HomeAction.SCREEN_OFF
        !hubSet -> HomeAction.SHOW_PAIRING
        else -> HomeAction.NONE
    }
}

data class WatchdogLimits(val noFramesSeconds: Long, val flatLevelSeconds: Long, val flatLevelRms: Double) {
    companion object {
        /**
         * The terminal's self-test (specs/Phone-PWA.md § The Terminal App, "The
         * self-test"): a restart after 30 s without frames, or after 3 minutes
         * below the silence floor. The 3 minutes are shorter than the hub's
         * 5-minute deaf alert (specs/Voice-Apps.md § Voice Endpoints), so the
         * app tries its own restart before the operator is alerted.
         */
        fun forTerminal() = WatchdogLimits(noFramesSeconds = 30, flatLevelSeconds = 180, flatLevelRms = 0.0005)
    }
}

enum class Verdict { OK, RESTART_PIPELINE }

/**
 * The audio self-test (Phone-PWA.md § The Terminal App): no frames for `noFramesSeconds`, or a
 * level that never rises above `flatLevelRms` for `flatLevelSeconds` (a
 * microphone that delivers silence: "deaf"), restarts the audio pipeline.
 */
class Watchdog(private val limits: WatchdogLimits) {
    private var lastFrame: Long? = null
    private var lastSound: Long? = null
    private var since: Long? = null

    fun onFrames(nowSeconds: Long, rms: Double) {
        if (since == null) since = nowSeconds
        lastFrame = nowSeconds
        if (rms > limits.flatLevelRms) lastSound = nowSeconds
    }

    fun onPipelineRestarted(nowSeconds: Long) {
        lastFrame = nowSeconds
        lastSound = nowSeconds
        since = nowSeconds
    }

    fun isDeaf(nowSeconds: Long): Boolean {
        val start = since ?: return false
        val heard = lastSound ?: start
        return nowSeconds - heard > limits.flatLevelSeconds
    }

    fun check(nowSeconds: Long): Verdict {
        val frame = lastFrame ?: since ?: return Verdict.OK
        if (nowSeconds - frame > limits.noFramesSeconds) return Verdict.RESTART_PIPELINE
        if (isDeaf(nowSeconds)) return Verdict.RESTART_PIPELINE
        return Verdict.OK
    }
}

enum class ChargingState(val wire: String) {
    CHARGING("charging"),
    HELD_BY_CAP("held_by_cap"),
    FULL("full"),
    ON_BATTERY("on_battery");

    companion object {
        /** From Android's battery broadcast: plugged in, and BatteryManager.BATTERY_STATUS_*. */
        fun from(pluggedIn: Boolean, status: Int, level: Int): ChargingState = when {
            !pluggedIn -> ON_BATTERY
            status == 5 -> FULL
            status == 2 -> CHARGING
            else -> HELD_BY_CAP // plugged in and not charging: the charge cap holds it
        }
    }
}

/** The heartbeat the terminal sends the hub every 30 s (plan PHN-T2). */
data class Heartbeat(
    val uptimeSeconds: Long,
    val appVersion: String,
    val framesProcessed: Long,
    val levelP90: Double,
    val lastWakeEpochSeconds: Long?,
    val wifiRssi: Int?,
    val batteryPercent: Int,
    val batteryTempCelsius: Double,
    val charging: ChargingState,
    val capHolding: Boolean,
) {
    fun toJson(): String = buildString {
        append('{')
        append("\"uptime_s\":").append(uptimeSeconds)
        append(",\"app_version\":\"").append(appVersion.replace("\\", "\\\\").replace("\"", "\\\"")).append('"')
        append(",\"frames\":").append(framesProcessed)
        append(",\"level_p90\":").append(levelP90)
        append(",\"last_wake\":").append(lastWakeEpochSeconds?.toString() ?: "null")
        append(",\"wifi_rssi\":").append(wifiRssi?.toString() ?: "null")
        append(",\"battery_pct\":").append(batteryPercent)
        append(",\"battery_temp_c\":").append(batteryTempCelsius)
        append(",\"charging\":\"").append(charging.wire).append('"')
        append(",\"cap_holding\":").append(capHolding)
        append('}')
    }
}
