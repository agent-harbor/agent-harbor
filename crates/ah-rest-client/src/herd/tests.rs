// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The pacing rules, checked two ways.
//!
//! - Each rule's bounds over many draws from a seeded random source.
//! - A fleet of [`CLIENTS`] simulated wrappers through a hub restart. The
//!   pacers are the real ones. The clock is simulated: each client's next
//!   request is an event at a time, and the hub is a function of the time
//!   that answers or fails. Nothing sleeps, and a seeded source makes every
//!   run the same. The stand-ins are the clock and the hub: what is under
//!   test is when the pacers ask, not HTTP, which the callers' own tests
//!   cover against a real local server.

use super::*;
use std::cmp::Reverse;
use std::collections::{BinaryHeap, HashSet};

use rand::SeedableRng as _;
use rand::rngs::StdRng;

const DRAWS: usize = 2_000;

/// The wrappers of a busy fleet host.
const CLIENTS: usize = 200;

/// The wrappers' account-limits period.
const PERIOD: Duration = Duration::from_secs(30);

fn rng() -> StdRng {
    StdRng::seed_from_u64(0x5eed_4b11)
}

#[test]
fn the_reconnect_spread_covers_zero_to_thirty_seconds() {
    let mut rng = rng();
    let draws: Vec<Duration> = (0..DRAWS).map(|_| reconnect_spread(&mut rng)).collect();
    assert!(draws.iter().all(|wait| *wait <= RECONNECT_SPREAD));
    // Uniform over 0-30 s: some draws fall in each tenth of it.
    for tenth in 0..10u32 {
        let (low, high) = (
            RECONNECT_SPREAD * tenth / 10,
            RECONNECT_SPREAD * (tenth + 1) / 10,
        );
        assert!(
            draws.iter().any(|wait| *wait >= low && *wait < high),
            "no draw in {low:?}..{high:?}"
        );
    }
}

#[test]
fn a_period_is_drawn_again_within_twenty_percent() {
    let mut rng = rng();
    let draws: Vec<Duration> = (0..DRAWS).map(|_| jittered_period(PERIOD, &mut rng)).collect();
    assert!(
        draws
            .iter()
            .all(|wait| *wait >= Duration::from_secs(24) && *wait <= Duration::from_secs(36))
    );
    assert!(draws.iter().any(|wait| *wait < Duration::from_secs(25)));
    assert!(draws.iter().any(|wait| *wait > Duration::from_secs(35)));
    let distinct: HashSet<Duration> = draws.into_iter().collect();
    assert!(
        distinct.len() > DRAWS / 2,
        "the draws repeat: {}",
        distinct.len()
    );
}

#[test]
fn the_backoff_doubles_to_its_cap_and_resets_on_success() {
    let mut rng = rng();
    let mut backoff = Backoff::new(BACKOFF_BASE, BACKOFF_CAP);
    let mut steps = Vec::new();
    for _ in 0..9 {
        let wait = backoff.failed(Duration::MAX, None, &mut rng);
        let step = backoff.step().expect("backing off");
        assert!(wait <= step, "{wait:?} over its step {step:?}");
        steps.push(step.as_secs());
    }
    assert_eq!(steps, [1, 2, 4, 8, 16, 32, 60, 60, 60]);
    backoff.succeeded();
    assert_eq!(backoff.step(), None);
    backoff.failed(Duration::MAX, None, &mut rng);
    assert_eq!(backoff.step(), Some(BACKOFF_BASE));
}

#[test]
fn the_backoff_draws_with_full_jitter() {
    let mut rng = rng();
    let draws: Vec<Duration> = (0..DRAWS)
        .map(|_| {
            let mut backoff = Backoff::new(Duration::from_secs(10), Duration::from_secs(10));
            backoff.failed(Duration::MAX, None, &mut rng)
        })
        .collect();
    assert!(draws.iter().all(|wait| *wait <= Duration::from_secs(10)));
    assert!(draws.iter().any(|wait| *wait < Duration::from_secs(1)));
    assert!(draws.iter().any(|wait| *wait > Duration::from_secs(9)));
}

#[test]
fn the_backoff_never_answers_under_retry_after_and_bounds_it() {
    let mut rng = rng();
    let retry_after = Duration::from_secs(20);
    for _ in 0..DRAWS {
        let mut backoff = Backoff::new(BACKOFF_BASE, BACKOFF_CAP);
        let wait = backoff.failed(Duration::MAX, Some(retry_after), &mut rng);
        assert!(
            wait >= retry_after && wait <= retry_after + BACKOFF_BASE,
            "{wait:?}"
        );
    }
    // A hub that asks for hours is honoured only up to the ceiling.
    let mut backoff = Backoff::new(BACKOFF_BASE, BACKOFF_CAP);
    let wait = backoff.failed(
        Duration::MAX,
        Some(Duration::from_secs(24 * 3600)),
        &mut rng,
    );
    assert!(wait >= MAX_RETRY_AFTER && wait <= MAX_RETRY_AFTER + BACKOFF_BASE);
}

#[test]
fn retry_after_reads_seconds_and_http_dates() {
    let now = SystemTime::UNIX_EPOCH + Duration::from_secs(1_700_000_000);
    assert_eq!(parse_retry_after("5", now), Some(Duration::from_secs(5)));
    assert_eq!(
        parse_retry_after(" 120 ", now),
        Some(Duration::from_secs(120))
    );
    let later = httpdate::fmt_http_date(now + Duration::from_secs(90));
    assert_eq!(
        parse_retry_after(&later, now),
        Some(Duration::from_secs(90))
    );
    let earlier = httpdate::fmt_http_date(now - Duration::from_secs(90));
    assert_eq!(parse_retry_after(&earlier, now), Some(Duration::ZERO));
    assert_eq!(parse_retry_after("soon", now), None);
    assert_eq!(parse_retry_after("-5", now), None);
    assert_eq!(parse_retry_after("", now), None);
    assert_eq!(
        bounded_retry_after(Duration::from_secs(999_999)),
        MAX_RETRY_AFTER
    );
    assert_eq!(
        bounded_retry_after(Duration::from_secs(30)),
        Duration::from_secs(30)
    );
}

/// A response's `Retry-After` is read from its headers: none without the
/// header or with a malformed one, otherwise the wait it names.
#[test]
fn the_retry_after_of_a_response_is_read_from_its_headers() {
    use reqwest::header::{HeaderMap, HeaderValue, RETRY_AFTER};
    let mut headers = HeaderMap::new();
    assert_eq!(retry_after_header(&headers), None);
    headers.insert(RETRY_AFTER, HeaderValue::from_static("45"));
    assert_eq!(retry_after_header(&headers), Some(Duration::from_secs(45)));
    headers.insert(RETRY_AFTER, HeaderValue::from_static("soon"));
    assert_eq!(retry_after_header(&headers), None);
}

#[test]
fn failures_are_classed_by_what_they_say_about_the_hub() {
    for status in [500, 502, 503, 504, 429] {
        assert_eq!(
            HubFailure::of_status(status),
            HubFailure::Failing,
            "{status}"
        );
    }
    for status in [400, 401, 403, 404, 409] {
        assert_eq!(
            HubFailure::of_status(status),
            HubFailure::Refused,
            "{status}"
        );
    }
    assert_eq!(
        HubFailure::of_error(&RestClientError::Timeout),
        HubFailure::Failing
    );
    assert_eq!(
        HubFailure::of_error(&RestClientError::Sse("connection closed".into())),
        HubFailure::Failing
    );
    assert_eq!(
        HubFailure::of_error(&RestClientError::Auth("expired".into())),
        HubFailure::Refused
    );
}

#[test]
fn a_poll_starts_within_its_period_and_backs_off_while_the_hub_fails() {
    let mut rng = rng();
    let mut pacer = PollPacer::new(PERIOD);
    assert!((0..DRAWS).all(|_| pacer.first_wait(&mut rng) <= PERIOD));
    // Failing: never sooner than the period's draw, and the step grows to
    // four periods (2 minutes).
    let mut waits = Vec::new();
    for _ in 0..6 {
        let wait = pacer.failed(HubFailure::Failing, None, &mut rng);
        assert!(
            wait >= Duration::from_secs(24) && wait <= POLL_BACKOFF_CAP,
            "{wait:?}"
        );
        waits.push(wait);
    }
    assert!(pacer.backing_off());
    assert_eq!(pacer.backoff.step(), Some(POLL_BACKOFF_CAP));
    // Retry-After is honoured.
    let wait = pacer.failed(
        HubFailure::Failing,
        Some(Duration::from_secs(150)),
        &mut rng,
    );
    assert!(wait >= Duration::from_secs(150), "{wait:?}");
    let wait = pacer.failed(HubFailure::Refused, Some(Duration::from_secs(50)), &mut rng);
    assert!(wait >= Duration::from_secs(50), "{wait:?}");
    // An answer puts it back on the period.
    let wait = pacer.answered(&mut rng);
    assert!(!pacer.backing_off());
    assert!(wait >= Duration::from_secs(24) && wait <= Duration::from_secs(36));
    // A short period (a test's) scales its cap with it.
    let mut short = PollPacer::new(Duration::from_millis(50));
    for _ in 0..10 {
        assert!(short.failed(HubFailure::Failing, None, &mut rng) <= Duration::from_millis(200));
    }
}

/// While the hub keeps failing, a poll waits up to two minutes between
/// attempts and no longer: a 30 s poll's step reaches its four periods, and
/// a 60 s poll's stops at two minutes rather than at four periods.
#[test]
fn a_failing_hub_is_polled_up_to_two_minutes_apart_whatever_the_period() {
    let mut rng = rng();
    let two_minutes = Duration::from_secs(2 * 60);
    for period in [PERIOD, Duration::from_secs(60)] {
        let mut pacer = PollPacer::new(period);
        let longest = (0..DRAWS)
            .map(|_| pacer.failed(HubFailure::Failing, None, &mut rng))
            .max()
            .unwrap_or_default();
        assert!(longest <= two_minutes, "{period:?}: {longest:?}");
        assert!(longest > two_minutes * 9 / 10, "{period:?}: {longest:?}");
    }
}

/// A long-period poll with a short first spread (the account view's hub
/// fallback: every 5 minutes) reads once within the spread, then keeps its
/// period: the first read moves earlier and no read is added.
#[test]
fn a_long_poll_with_a_short_first_spread_reads_first_within_it_then_keeps_its_period() {
    let mut rng = rng();
    let five_minutes = Duration::from_secs(5 * 60);
    let spread = Duration::from_secs(3);
    let mut pacer = PollPacer::new(five_minutes).with_first_spread(spread);
    let firsts: Vec<Duration> = (0..DRAWS).map(|_| pacer.first_wait(&mut rng)).collect();
    assert!(
        firsts.iter().all(|wait| *wait <= spread),
        "{:?}",
        firsts.iter().max()
    );
    // Spread over the 3 s, not all at once.
    assert!(firsts.iter().any(|wait| *wait < Duration::from_millis(500)));
    assert!(firsts.iter().any(|wait| *wait > Duration::from_millis(2500)));
    // After the first answer the cadence is the period's, as without it.
    let wait = pacer.answered(&mut rng);
    assert!(
        wait >= Duration::from_secs(240) && wait <= Duration::from_secs(360),
        "{wait:?}"
    );
    // The spread never widens the first wait past the period.
    let short = PollPacer::new(Duration::from_secs(1)).with_first_spread(spread);
    assert!((0..DRAWS).all(|_| short.first_wait(&mut rng) <= Duration::from_secs(1)));
    // Without it, the first poll is still drawn over the whole period.
    let plain = PollPacer::new(five_minutes);
    assert!((0..DRAWS).any(|_| plain.first_wait(&mut rng) > Duration::from_secs(60)));
}

#[test]
fn a_stream_connects_first_within_three_seconds_and_backs_off_by_failure() {
    let mut rng = rng();
    let mut pacer = StreamPacer::new();
    assert!((0..DRAWS).all(|_| pacer.first_wait(&mut rng) <= FIRST_CONNECT_SPREAD));
    // A stream that delivered something and then ended: the spread.
    pacer.progressed();
    let wait = pacer.ended(&mut rng);
    assert!(wait <= RECONNECT_SPREAD, "{wait:?}");
    // The hub failing: draws up to a minute at most.
    for _ in 0..12 {
        assert!(pacer.failed(HubFailure::Failing, None, &mut rng) <= BACKOFF_CAP);
    }
    // A refused session: draws up to five minutes.
    let refused: Vec<Duration> =
        (0..200).map(|_| pacer.failed(HubFailure::Refused, None, &mut rng)).collect();
    assert!(refused.iter().all(|wait| *wait <= REFUSED_BACKOFF_CAP));
    assert!(refused.iter().any(|wait| *wait > BACKOFF_CAP));
    // A stream that keeps ending without progress backs off past the
    // spread, up to the minute.
    assert!((0..200).all(|_| pacer.ended(&mut rng) <= BACKOFF_CAP));
    assert!((0..200).any(|_| pacer.ended(&mut rng) > RECONNECT_SPREAD));
}

/// A stream the hub keeps refusing (a session it may never serve) is
/// retried minutes apart: its waits reach up to five minutes, and no longer.
#[test]
fn a_refused_stream_is_retried_up_to_five_minutes_apart() {
    let mut rng = rng();
    let five_minutes = Duration::from_secs(5 * 60);
    let mut pacer = StreamPacer::new();
    let longest = (0..DRAWS)
        .map(|_| pacer.failed(HubFailure::Refused, None, &mut rng))
        .max()
        .unwrap_or_default();
    assert!(longest <= five_minutes, "{longest:?}");
    assert!(longest > five_minutes * 9 / 10, "{longest:?}");
}

/// What the simulated hub does with a request at a time since its restart.
#[derive(Clone, Copy)]
enum HubState {
    /// Answers.
    Up,
    /// Fails it, sending this `Retry-After`.
    Failing(Option<Duration>),
}

/// A request one simulated wrapper makes.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Debug)]
enum Request {
    /// A connection of the usage stream.
    Stream,
    /// An account-limits poll.
    Poll,
}

/// One request the hub received: when (since the restart), from which
/// client, which kind, and whether it was answered.
#[derive(Debug, Clone, Copy)]
struct Arrival {
    at: Duration,
    client: usize,
    request: Request,
    answered: bool,
}

/// [`CLIENTS`] wrappers through a hub restart at time zero, for `horizon`.
///
/// Before the restart each wrapper holds a stream that has delivered records
/// and polls on its own phase within the period. The restart ends every
/// stream. `hub` says how the hub treats a request at each time. A stream
/// connection that is answered stays up to the horizon; a poll that is
/// answered schedules the next. `stream_wait`, given a pacer and the random
/// source, is the wait after a stream ends (the rule under test, or an old
/// one to compare).
fn restart(
    horizon: Duration,
    hub: impl Fn(Duration) -> HubState,
    stream_wait: impl Fn(&mut StreamPacer, &mut StdRng) -> Duration,
) -> Vec<Arrival> {
    let mut rng = rng();
    let mut streams: Vec<StreamPacer> = (0..CLIENTS).map(|_| StreamPacer::new()).collect();
    let mut polls: Vec<PollPacer> = (0..CLIENTS).map(|_| PollPacer::new(PERIOD)).collect();
    let mut queue = BinaryHeap::new();
    for (client, stream) in streams.iter_mut().enumerate() {
        stream.progressed();
        let wait = stream_wait(stream, &mut rng);
        queue.push(Reverse((wait, client, Request::Stream)));
        // The poll's phase before the restart: anywhere within a period.
        queue.push(Reverse((
            full_jitter(PERIOD, &mut rng),
            client,
            Request::Poll,
        )));
    }
    let mut arrivals = Vec::new();
    while let Some(Reverse((at, client, request))) = queue.pop() {
        if at >= horizon {
            break;
        }
        let state = hub(at);
        arrivals.push(Arrival {
            at,
            client,
            request,
            answered: matches!(state, HubState::Up),
        });
        let wait = match (request, state) {
            (Request::Stream, HubState::Up) => {
                streams[client].progressed();
                continue;
            }
            (Request::Stream, HubState::Failing(retry_after)) => {
                streams[client].failed(HubFailure::Failing, retry_after, &mut rng)
            }
            (Request::Poll, HubState::Up) => polls[client].answered(&mut rng),
            (Request::Poll, HubState::Failing(retry_after)) => {
                polls[client].failed(HubFailure::Failing, retry_after, &mut rng)
            }
        };
        queue.push(Reverse((at + wait, client, request)));
    }
    arrivals
}

/// The requests in each whole second of `0..seconds`.
fn per_second(arrivals: &[Arrival], seconds: u64) -> Vec<usize> {
    let mut buckets = vec![0usize; seconds as usize];
    for arrival in arrivals {
        let second = arrival.at.as_secs();
        if second < seconds {
            buckets[second as usize] += 1;
        }
    }
    buckets
}

/// Whether no second of `buckets` holds more than twice their mean.
fn flat(buckets: &[usize]) -> Result<(), String> {
    flat_within(buckets, 2.0)
}

/// Whether no second of `buckets` holds more than `factor` times their mean.
fn flat_within(buckets: &[usize], factor: f64) -> Result<(), String> {
    let mean = buckets.iter().sum::<usize>() as f64 / buckets.len() as f64;
    let peak = *buckets.iter().max().unwrap_or(&0);
    if peak as f64 <= factor * mean {
        Ok(())
    } else {
        Err(format!(
            "peak {peak}/s over {factor} times the mean {mean:.1}/s: {buckets:?}"
        ))
    }
}

#[test]
fn two_hundred_wrappers_return_from_a_restart_spread_over_thirty_seconds() {
    let horizon = Duration::from_secs(30);
    let arrivals = restart(horizon, |_| HubState::Up, |pacer, rng| pacer.ended(rng));
    let streams: Vec<Arrival> =
        arrivals.iter().copied().filter(|a| a.request == Request::Stream).collect();
    assert_eq!(streams.len(), CLIENTS, "each stream reconnects once");
    // The whole herd, streams and polls together.
    flat(&per_second(&arrivals, 30)).expect("the restart's 30 s are flat");
    // The reconnects alone are spread too. They are 200 uniform draws over
    // 30 s, about 6.7 a second, so a second's count varies by about 2.6 (the
    // square root): a uniform spread peaks near twice the mean by chance
    // alone, and 2.5 times is the bound that tells a spread from a herd.
    flat_within(&per_second(&streams, 30), 2.5).expect("the reconnects are spread");

    // The rule this replaces (125-250 ms after a stream that delivered
    // records) puts every reconnect in the first second: the check above
    // would catch it.
    let old = restart(
        horizon,
        |_| HubState::Up,
        |_, rng| rng.gen_range(Duration::from_millis(125)..=Duration::from_millis(250)),
    );
    let old_streams: Vec<Arrival> =
        old.into_iter().filter(|a| a.request == Request::Stream).collect();
    assert_eq!(per_second(&old_streams, 30)[0], CLIENTS);
    assert!(flat_within(&per_second(&old_streams, 30), 2.5).is_err());
}

#[test]
fn a_mass_relaunch_spreads_the_first_polls_over_the_period() {
    let mut rng = rng();
    let pacer = PollPacer::new(PERIOD);
    let firsts: Vec<Arrival> = (0..CLIENTS)
        .map(|client| Arrival {
            at: pacer.first_wait(&mut rng),
            client,
            request: Request::Poll,
            answered: true,
        })
        .collect();
    flat(&per_second(&firsts, 30)).expect("the first polls are flat");
    let streams = StreamPacer::new();
    assert!((0..CLIENTS).all(|_| streams.first_wait(&mut rng) <= FIRST_CONNECT_SPREAD));
}

#[test]
fn a_failing_hub_backs_the_wrappers_off() {
    // The hub answers 503 for its first minute back, then serves.
    let failing_for = Duration::from_secs(60);
    let horizon = Duration::from_secs(180);
    let arrivals = restart(
        horizon,
        |at| {
            if at < failing_for {
                HubState::Failing(None)
            } else {
                HubState::Up
            }
        },
        |pacer, rng| pacer.ended(rng),
    );
    let failed: Vec<&Arrival> = arrivals.iter().filter(|a| !a.answered).collect();

    // Polls: never more often than the period's lower bound, failing or not.
    for client in 0..CLIENTS {
        let times: Vec<Duration> = arrivals
            .iter()
            .filter(|a| a.client == client && a.request == Request::Poll)
            .map(|a| a.at)
            .collect();
        for pair in times.windows(2) {
            assert!(
                pair[1] - pair[0] >= Duration::from_secs(24),
                "client {client}: {times:?}"
            );
        }
    }

    // Streams: the attempts each wrapper makes against the failing hub stay
    // few, and thin out as the backoff grows.
    let attempts = |client: usize| {
        failed
            .iter()
            .filter(|a| a.client == client && a.request == Request::Stream)
            .count()
    };
    let total: usize = (0..CLIENTS).map(attempts).sum();
    let most = (0..CLIENTS).map(attempts).max().unwrap_or(0);
    assert!(
        total <= CLIENTS * 8,
        "{total} stream attempts in the failing minute"
    );
    assert!(
        most <= 15,
        "a wrapper made {most} attempts in the failing minute"
    );
    let streams_failed: Vec<Arrival> =
        failed.iter().filter(|a| a.request == Request::Stream).map(|a| **a).collect();
    let buckets = per_second(&streams_failed, 60);
    let (first, last): (usize, usize) = (buckets[..30].iter().sum(), buckets[30..].iter().sum());
    assert!(
        last < first,
        "the attempts did not thin out: {first} then {last}"
    );

    // Every stream is back once the hub serves, within a minute.
    for client in 0..CLIENTS {
        assert!(
            arrivals.iter().any(|a| a.client == client
                && a.request == Request::Stream
                && a.answered
                && a.at < failing_for + BACKOFF_CAP + BACKOFF_BASE),
            "client {client} did not reconnect"
        );
    }
}

#[test]
fn a_hub_asking_to_retry_later_is_not_asked_sooner() {
    let retry_after = Duration::from_secs(20);
    let failing_for = Duration::from_secs(45);
    let arrivals = restart(
        Duration::from_secs(150),
        |at| {
            if at < failing_for {
                HubState::Failing(Some(retry_after))
            } else {
                HubState::Up
            }
        },
        |pacer, rng| pacer.ended(rng),
    );
    for client in 0..CLIENTS {
        for request in [Request::Stream, Request::Poll] {
            let mine: Vec<&Arrival> =
                arrivals.iter().filter(|a| a.client == client && a.request == request).collect();
            for pair in mine.windows(2) {
                if !pair[0].answered {
                    assert!(
                        pair[1].at - pair[0].at >= retry_after,
                        "client {client} {request:?} came back after {:?}",
                        pair[1].at - pair[0].at
                    );
                }
            }
        }
    }
}
