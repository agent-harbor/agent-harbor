// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

package com.agentharbor.terminal.core

// Tests of the gate on the hub the terminal listens for (specs/Voice-Apps.md
// § The Trigger Pipeline: an excerpt leaves only over the paired, encrypted
// link; § Health, `cannotListen`).

import kotlin.test.Test
import kotlin.test.assertEquals
import kotlin.test.assertNull
import kotlin.test.assertTrue

class ListenGateTest {
    @Test
    fun `an https hub, a loopback hub and no hub are listened for`() {
        for (ok in listOf("https://hub.example:8443", "https://hub.example/", "http://127.0.0.1:8080", "http://localhost", null)) {
            assertNull(ListenGate.cannotListen(ok), "$ok")
        }
    }

    @Test
    fun `a plain-http hub is not, and the reason says why`() {
        for (bad in listOf("http://hub.example:8080", "HTTP://Hub.Example", " http://192.168.1.10:3000/ ")) {
            assertEquals(ListenGate.NEEDS_HTTPS, ListenGate.cannotListen(bad), bad)
        }
    }

    @Test
    fun `an invalid stored URL is not mistaken for a plain-http one`() {
        for (bad in listOf("http://localhost/path", "http://hub.example/path", "ftp://hub.example", "hub.example", "http://")) {
            val reason = ListenGate.cannotListen(bad)
            assertTrue(reason != null && reason.startsWith("the stored hub URL is not valid"), "$bad: $reason")
        }
    }

    @Test
    fun `the beat says off and why, even while a session holds the microphone`() {
        val report = ListeningReport(0, 0.0, null, null, null, listening = false, notListeningReason = "handed to a session", restartsSinceLast = 0)
        val beat = EndpointBeat.from(
            uptimeSecs = 30, report = report, sessionHoldsMic = true, lastSpotterHit = null, rssiDbm = null,
            batteryPct = null, temperatureC = null, charging = null, powerLog = emptyList(), refusedBy = ListenGate.NEEDS_HTTPS,
        )
        val o = MiniJson.parse(beat.toJson()) as Map<*, *>
        assertEquals("off", o["listening"])
        assertEquals(ListenGate.NEEDS_HTTPS, o["cannotListen"])
    }
}
