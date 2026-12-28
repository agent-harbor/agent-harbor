// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

package com.agentharbor.terminal.core

import java.time.Duration
import java.time.Instant
import java.time.format.DateTimeParseException

/**
 * A fixed cadence counted from the start of the last firing (Phone-PWA.md
 * § The Terminal App, "The beat goes to the hub"): a loop that stalled
 * fires once when it wakes, never a burst for the firings it missed.
 */
class Cadence(private val every: Duration, first: Instant) {
    private var next: Instant = first

    /** True when a firing is due at [now]; the next one is then [every] after [now]. */
    fun due(now: Instant): Boolean {
        if (now.isBefore(next)) return false
        next = now.plus(every)
        return true
    }
}

/** Where the terminal keeps its endpoint id between starts (Android: its preferences). */
interface LinkStore {
    var endpointId: String?
}

/** What the terminal knows about its link to the hub; Home shows the code and the errors. */
sealed class LinkState {
    /** No hub was given yet: there is nothing to pair with. */
    object NoHub : LinkState()

    /** A hub was given and nothing has been asked of it yet. */
    object Connecting : LinkState()

    /** The hub's URL is refused (plain http): beats go to the terminal's own log only. */
    data class HubRefused(val reason: String) : LinkState()

    /** The endpoint key cannot be used (Voice-Apps § Pairing, step 1). */
    data class KeyUnavailable(val reason: String) : LinkState()

    /** A pairing waits for the user to type [code] on a trusted device. */
    data class Pairing(val code: String, val pairingId: String) : LinkState()

    /** The hub could not be reached; the terminal tries again, keeping what it has. */
    data class Unreachable(val paired: Boolean) : LinkState()

    /** Paired as [endpointId]; [lastBeat] is how the last beat went, if one was sent. */
    data class Paired(val endpointId: String, val lastBeat: BeatResult? = null) : LinkState()

    /**
     * The hub refused a signed request for any reason but "unpaired" (a stale
     * clock, a bad signature, a replayed nonce, or no reason given): the
     * terminal keeps its endpoint id, shows [message] and tries again at the
     * next beat.
     */
    data class Refused(val endpointId: String?, val message: String) : LinkState()
}

/**
 * The terminal's link to its hub (Phone-PWA.md § The Terminal App, "Pairing on
 * the phone" and "The beat goes to the hub", Proposed 2026-12-25): pairs with
 * the hub it was given when it holds no endpoint id, polls the pairing, and
 * once paired sends the heartbeat every 30 s. Listening never waits for it.
 *
 * [tick] does at most one hub request per call (a cancelled pairing, which
 * starts its replacement at once, does two), so the caller's loop stays
 * responsive.
 */
class TerminalLink(
    private val hub: HubConfig?,
    private val hubRefusal: String?,
    private val signer: () -> DeviceSigner,
    private val store: LinkStore,
    private val deviceName: String,
    private val surface: EndpointSurface,
    private val http: HubHttp = UrlConnectionHttp(),
    private val clock: () -> Instant = Instant::now,
    val powerLog: PowerLog = PowerLog(),
    pollEvery: Duration = POLL_EVERY,
    beatEvery: Duration = BEAT_EVERY,
) {
    private val beats = Cadence(beatEvery, clock())
    private val polls = Cadence(pollEvery, clock())
    private var key: DeviceSigner? = null
    private var pending: PendingPairing? = null
    private var sender: HeartbeatSender? = null

    /**
     * True while a `not_paired` answer is being acted on: the terminal pairs
     * again but keeps its old endpoint id (in [store]) until the new pairing is
     * `paired`, so a wrong `not_paired` (a restored hub database, a forged
     * answer) cannot lock it out: the old key is still pinned, the new
     * pairing gets 409, and the terminal goes back to the old id.
     */
    private var repairing = false

    var state: LinkState = initialState()
        private set

    private fun initialState(): LinkState = when {
        hubRefusal != null -> LinkState.HubRefused(hubRefusal)
        hub == null -> LinkState.NoHub
        else -> store.endpointId?.let { LinkState.Paired(it) } ?: LinkState.Connecting
    }

    /** One step: the state after it, and the beat to log when one was due (sent or not). */
    data class Step(val state: LinkState, val beat: EndpointBeat?)

    /** One step of the link at the clock's time; [beat] builds the heartbeat when one is due. */
    fun tick(beat: () -> EndpointBeat): Step {
        val now = clock()
        val due = if (beats.due(now)) beat() else null
        val hub = hub
        if (hub == null || hubRefusal != null) return Step(state, due)
        val signer = key ?: try {
            signer().also { key = it }
        } catch (e: KeyUnavailable) {
            state = LinkState.KeyUnavailable(e.reason)
            return Step(state, due)
        }
        val endpointId = store.endpointId
        if (endpointId == null || repairing) {
            if (polls.due(now)) pairStep(hub, signer, now, endpointId)
        } else if (due != null) {
            sendBeat(hub, signer, endpointId, due)
        }
        return Step(state, due)
    }

    /** One pairing request; [oldId] is the endpoint id kept while pairing again. */
    private fun pairStep(hub: HubConfig, signer: DeviceSigner, now: Instant, oldId: String?) {
        val client = PairingClient(hub, signer, http, clock)
        val p = pending?.takeUnless { expired(it, now) }
        try {
            if (p == null) {
                val started = client.start(deviceName, surface)
                pending = started
                state = LinkState.Pairing(started.code, started.pairingId)
                return
            }
            when (val outcome = client.status(p.pairingId)) {
                PairingOutcome.Pending -> state = LinkState.Pairing(p.code, p.pairingId)
                is PairingOutcome.Paired -> {
                    // Only now does the new id replace the old one.
                    store.endpointId = outcome.endpointId
                    pending = null
                    repairing = false
                    sender = null
                    state = LinkState.Paired(outcome.endpointId)
                }
                // A cancelled pairing starts a new one at once, with a new code.
                PairingOutcome.Cancelled -> {
                    pending = null
                    val started = client.start(deviceName, surface)
                    pending = started
                    state = LinkState.Pairing(started.code, started.pairingId)
                }
            }
        } catch (e: PairingException) {
            if (e.failure == PairingFailure.UNPAIRED) {
                // The hub forgot the waiting pairing: the next poll starts a new one.
                pending = null
                state = LinkState.Connecting
                return
            }
            if (e.failure == PairingFailure.ALREADY_PAIRED && oldId != null) {
                // The key is still pinned, so the old id is still good: go back to it
                // and try it at the next beat.
                repairing = false
                pending = null
                state = LinkState.Paired(oldId)
                return
            }
            state = when (e.failure) {
                PairingFailure.UNREACHABLE -> LinkState.Unreachable(paired = oldId != null)
                else -> LinkState.Refused(oldId, e.message ?: e.failure.name)
            }
        }
    }

    private fun expired(p: PendingPairing, now: Instant): Boolean = try {
        !now.isBefore(Instant.parse(p.expiresAt))
    } catch (e: DateTimeParseException) {
        true
    }

    private fun sendBeat(hub: HubConfig, signer: DeviceSigner, endpointId: String, beat: EndpointBeat) {
        val s = sender ?: HeartbeatSender(hub, signer, endpointId, powerLog, http, clock).also { sender = it }
        val result = s.send(beat)
        state = when (result) {
            is BeatResult.Accepted -> LinkState.Paired(endpointId, result)
            is BeatResult.Refused -> when (result.failure) {
                PairingFailure.UNREACHABLE -> LinkState.Unreachable(paired = true)
                // The one answer that pairs again: `not_paired`. The key stays, so the hub finds
                // the device's entry again; the next poll starts the new pairing.
                PairingFailure.UNPAIRED -> {
                    // Pair again, with the same key, keeping the old id until the new one is paired.
                    repairing = true
                    pending = null
                    LinkState.Connecting
                }
                else -> LinkState.Refused(endpointId, "the hub refused the heartbeat (${result.status})")
            }
        }
    }

    companion object {
        /** How often a pending pairing is asked about. */
        val POLL_EVERY: Duration = Duration.ofSeconds(5)

        /** Voice-Apps § Health: a heartbeat every 30 s. */
        val BEAT_EVERY: Duration = Duration.ofSeconds(30)
    }
}
