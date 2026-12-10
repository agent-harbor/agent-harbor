---
title: Phone PWA
status: Draft
last_updated: 2026-12-10
---

# Phone PWA

<!-- cspell:words WebAPK VAPID CallKit PushKit CallStyle geolocation beforeinstallprompt appinstalled OLED dismissable Automator -->

> **Status:** ☐ Planned. Plan: [Agent Harbor Phone](../milestones/2026-11-27-Agent-Harbor-Phone.milestones.org).
> [The listening indicator](#the-listening-indicator) is Proposed (privacy finding #139b,
> 2026-12-10) and not approved.

_Approved 2026-11-27 by ZK (relayed by voice-mgr, from the phone proposal of the
same day)._

## Summary

The hub's WebUI is installable on a phone as a progressive web app: a Home Screen icon that
opens the WebUI full-screen, receives push notifications, opens an incoming call when the user
taps it, and records rough voice notes in one tap. It needs no app store and no developer
account. Ringing a locked phone, the iOS Action Button and the Android Quick Settings tile need
the native shell ([The Native Shell](#the-native-shell-p2)).

## Goals

- One WebUI on every device: the PWA is the hub's WebUI, not a second app.
- Notifications and calls reach the phone when the app is closed.
- A voice note is at most two taps from the Home Screen and never waits for an answer.

## Non-Goals

- Call behaviour and the call surfaces: [Voice-Channel.md](Voice-Channel.md), and
  [WebUI-PRD.md](WebUI-PRD.md) § Incoming Calls.
- Which sink a notification takes: [Notification-Routing.md](Notification-Routing.md).
- Offline use of tasks and sessions: the service worker caches only the app shell.
- Always-on listening in the PWA or the shell (see [The Terminal App](#the-terminal-app-android)).

## Platforms

|                                | Android (Chrome)                               | iOS / iPadOS (Safari)                                                              |
| ------------------------------ | ---------------------------------------------- | ---------------------------------------------------------------------------------- |
| Install                        | Chrome's install prompt, or menu → Install app | Share → Add to Home Screen (no prompt; the WebUI shows a guide)                    |
| Push                           | Yes, with the app closed                       | Only when installed, iOS 16.4+; permission only from a user action                 |
| Notification actions           | Yes (Answer, Decline)                          | No: a tap opens the target                                                         |
| Icon shortcut "New voice note" | Manifest `shortcuts` (long-press the icon)     | None: the capture page is one tap inside the app; an iOS Shortcut can open its URL |
| Audio during a call            | In the foreground                              | In the foreground; it stops when the screen locks or the app leaves the foreground |
| Badge                          | Badging API                                    | Badging API (installed only)                                                       |

Sources: [WebKit, Web Push for Web Apps on iOS and iPadOS](https://webkit.org/blog/13878/web-push-for-web-apps-on-ios-and-ipados/);
[MDN, Web app manifest `shortcuts`](https://developer.mozilla.org/en-US/docs/Web/Manifest/Reference/shortcuts);
[web.dev, WebAPKs on Android](https://web.dev/articles/webapks);
[WebKit bug 198277](https://bugs.webkit.org/show_bug.cgi?id=198277) (audio in a backgrounded standalone web app).

## The Origin

The PWA is bound to one HTTPS origin: its install, service worker, push subscription and
sign-in all belong to it. So the hub has **one** name that phones use both at home and away,
with a certificate the phone's stock browser trusts without installing a root. A second name for
the same hub is a second app to the phone. The origin is configured once (`[webui] public_origin`)
and the manifest's `start_url`, `scope` and `id` are relative to it.

Which origin a phone uses:

- **Hosted users:** the production hub's origin, `https://agent-harbor.com`. No user gets a name
  of their own. The hosted WebUI is served through the hosted platform's front door rather than by
  `ah-rest-server`, and it serves the same manifest, service worker and headers.
- **A self-hosted hub:** the hub's operator brings one public name with a publicly trusted
  certificate (for example from ACME), and sets it as `[webui] public_origin`.
- **Fallback:** a certificate from a private root (the hub's internal CA, or a home-network
  development root) works only on phones where that root was installed by hand. Whether Chrome
  installs the app and whether push works with such a root is unverified.
- **Development:** `localhost-app.agent-harbor.com`, which resolves to the loopback address, for
  a phone connected to the developer's machine, and `dev-app.agent-harbor.com` for a development
  hub on the local network. They follow the environment-prefix naming of production names, and
  they are never offered to users.

☐ Proposed, approval pending (2026-11-27): the text of this list, including the development names and what the hosted front door serves, was written by the driver and has not been shown to the operator. His decisions behind it (relayed by voice-mgr, 2026-11-27) were that end users use the production hub at agent-harbor.com and no user gets a subdomain, and that the name proposed for the home hub becomes a development name.

## The Manifest

Served at `/manifest.webmanifest` (`application/manifest+json`) and linked from `index.html`:

- `id` and `start_url` `/`, `scope` `/`, `display` `standalone`, `name` "Agent Harbor",
  `short_name` "Harbor", and `theme_color` / `background_color` from the brand tokens;
- icons at 192 and 512 px, `any` and `maskable`, plus a 180 px `apple-touch-icon`, generated from
  the app-icon master;
- `shortcuts`: "New voice note" → `/notes/new?source=shortcut`, and "Inbox" → `/inbox`.

Reference: [W3C, Web Application Manifest](https://www.w3.org/TR/appmanifest/).

## Installing

The WebUI offers the install in a small banner at the bottom of the app's pages, on a phone's
browser only: a touch screen (`pointer: coarse`), not already the installed app
(`display-mode: standalone`, or `navigator.standalone` on iOS), and not the desktop app.

- **Android (Chrome):** the banner appears once Chrome fires `beforeinstallprompt`, which it does
  only when the app is installable. Its **Install** button shows Chrome's own prompt; the banner
  goes away when the app is installed (`appinstalled`) or the prompt is answered.
- **iOS / iPadOS:** Safari has no prompt, so the banner is the guide: "Tap Share, then Add to Home
  Screen."
- **Not now** hides the banner on that browser (its local storage) until the site's data is
  cleared. Installing from the browser's menu stays possible.

_Approved 2026-12-01 by ZK (mobile-pwa approvals, relayed by voice-mgr)._

References: [web.dev, How to provide your own in-app install experience](https://web.dev/articles/customize-install);
[MDN, `display-mode`](https://developer.mozilla.org/en-US/docs/Web/CSS/@media/display-mode).

## The Service Worker

One worker at `/sw.js` (scope `/`, served `Cache-Control: no-cache`, `Service-Worker-Allowed: /`):

- **Cache:** the app shell only (the CSR bundle's hashed assets and `index.html`), versioned by
  the bundle hash. It never caches an `/api/` response. A new bundle activates on the next launch.
- **Push:** shows each push ([Push](#push)), and closes a shown notification on a retract.
- **Click:** focuses an open window of the app or opens one at the push's `url`.
- **Notes:** uploads queued notes when the network returns ([Voice Notes on the Phone](#voice-notes-on-the-phone)).
  _Approved 2026-12-07 by ZK (mobile-pwa, Phone-PWA design from the plan)._ It registers a
  Background Sync for the queue where the browser has one (Chromium), so the notes go up even
  with the app closed; Safari has none, and the next launch uploads them.

Reference: [W3C, Service Workers](https://www.w3.org/TR/service-workers/).

## Push

Delivered by Notification-Routing's Push sink over Web Push
([RFC 8030](https://www.rfc-editor.org/rfc/rfc8030), encrypted per
[RFC 8291](https://www.rfc-editor.org/rfc/rfc8291), authenticated per
[RFC 8292](https://www.rfc-editor.org/rfc/rfc8292) VAPID). The PWA:

1. asks for notification permission only from the user's action in Settings → Notifications →
   "This device" (never on load);
2. subscribes with the hub's VAPID public key and registers the subscription with a device label
   the user can edit;
3. lists the user's devices in Settings, each removable, with "Send a test notification".

It uses Notification-Routing's push-subscription routes
([Notification-Routing.md § Push subscriptions](Notification-Routing.md#push-subscriptions)).
A hub without a VAPID key answers the key's route `503`, and the page says notifications are not
set up on that hub. The device id is a random id the browser keeps, and the label defaults to the
phone's kind ("Android phone", "iPhone"). A single-user daemon authenticates no user, so the routes
need one named: when the daemon answers that no user is known, the PWA names `operator`, the role
the WebUI's notifications already address. _Approved 2026-12-03 by ZK (PHN-M2, relayed by voice-mgr)._

A push carries `{v, kind, id, tag, title, body, url, actions?, badge?}`, where `kind` is
`notification`, `call` or `retract`. A push never carries secrets or session content beyond
`title` and `body`, which are written for a lock screen. A retract closes the notification with
the same `tag`, which is how a call answered elsewhere stops showing on the phone.

## Calls on the Phone

- A call reaches the PWA as a `call` push: "Agent Harbor is calling: <situation>". Answer and
  Decline are actions on Android; on iOS a tap opens the call page.
- The call page is WebUI-PRD § Incoming Calls' ring and in-call panel, laid out full-screen
  below 584 px with touch targets of at least 44 px. The microphone is asked on the first Answer.
- The phone is "reachable" for routing while it has a live subscription
  ([Voice-Channel.md](Voice-Channel.md) § Whereabouts).
- The PWA can't ring a locked phone and its audio stops in the background on iOS. The call page
  says so on a phone, and the call shows "reconnecting" when the app returns. A locked-phone ring
  is the native shell's.

## Voice Notes on the Phone

`/notes/new` is the rough-note capture surface of
[Communication-Channels.md](Communication-Channels.md#rough-notes):

- Opened from the shortcut, it is ready to record; one tap starts and one tap stops (a second
  design, hold-to-record, is a setting). It shows the elapsed time and a level meter.
- On stop it shows "Noted" and vibrates briefly where the platform allows, once the note is
  uploaded or its write to the queue below has committed. Nothing is read back.
- The audio is uploaded at once. Offline, it waits in the browser's storage (IndexedDB) and is
  uploaded by the service worker or the next launch; the phone deletes its copy when the hub
  acknowledges it. A note is never lost by closing the app.
- The browser may evict that storage under pressure unless the origin's storage is persistent.
  Before it queues its first note the PWA asks for persistence (`navigator.storage.persist()`).
  While persistence is not granted, the capture page shows the number of notes waiting and says
  they may be lost if the phone runs low on storage.
- A note whose write to the queue fails (a full quota, a storage error) is not "Noted": the page
  says it was not saved and keeps the audio in memory, uploading it when the network returns,
  until the page is closed.
- The microphone opens only while recording, on the user's tap.

_The note queue's durability ("Noted" once the queue write commits, persistent storage, a failed
queue write): approved 2026-12-04 by ZK (PHN-M4, relayed by voice-mgr)._

## Sign-In

An installed app on iOS has its own storage, separate from Safari, so the user signs in once
inside it. Sign-in on a phone defaults "Keep me signed in" to on. Opening from a notification is
a same-origin navigation, so the `SameSite=Strict` cookie is sent.

## Security

- `Permissions-Policy: camera=(), microphone=(self), geolocation=()`: the hub's own pages may ask
  for the microphone; embedded frames may not.
- The push subscription endpoints take the same cookie and same-origin checks as every other
  cookie-authenticated write.

## Testing

- Playwright projects with mobile emulation: Chromium as "Pixel 7" and WebKit as "iPhone 13".
- Pushes are delivered to the real service worker through CDP `ServiceWorker.deliverPushMessage`.
  The sink's encryption is checked against a local RFC 8030 endpoint.
- The microphone is Chromium's fake capture fed with a `say -o` WAV.
- Real phones verify what emulation can't: the vendor push path, the install, and iOS audio when
  the screen locks.

_Approved 2026-12-07 by ZK (mobile-pwa, Phone-PWA design from the plan)._

- **A phone in the development loop.** A phone connected over USB to a developer's machine runs
  the current build with no gated step: a development hub serves the CSR build from disk,
  `adb reverse` forwards its port to the phone, and Playwright drives Chrome on the phone through
  the forwarded adb server (`just phone-dev`).
- **The real origin in development.** `localhost-app.agent-harbor.com` reaches that hub through
  `adb reverse`, behind a local TLS front that holds the name's certificate. The certificate is
  issued through an ACME DNS-01 challenge, since the name resolves to the loopback address and
  no HTTP challenge can reach it.
- **The owner approves each change to a phone.** Nothing is installed on a phone, and none of
  its settings is changed, without its owner's approval of that step.

## The Native Shell (P2)

A later phase wraps the same WebUI in Capacitor. It adds:

- CallKit with PushKit on iOS, and Core-Telecom with a CallStyle notification and a full-screen
  intent on Android, so a call rings a locked phone;
- an App Intent (Action Button, Shortcuts) and an Android Quick Settings tile for a voice note;
- background audio for a call in progress.

The shell loads the hub origin, and its native parts call the same REST endpoints. It needs an
Apple Developer Program membership (push, PushKit, TestFlight), a Play Console account and a
Firebase project for FCM, which are the operator's to open.
A phone used as an always-on voice endpoint runs neither the PWA nor this shell: it runs the
Android terminal app ([The Terminal App](#the-terminal-app-android)).

## The Terminal App (Android)

A small native Android app turns a phone into an always-on voice endpoint of
[Voice-Apps.md](Voice-Apps.md#voice-endpoints). It is the phone's Device Owner, provisioned on a
phone with no accounts, and its persistent Home activity, so it starts at every boot and runs in
Lock Task mode. The Home activity starts the microphone foreground service, because Android 14
and later do not allow a microphone service to start at boot. The phone has no screen lock, so it
recovers from a reboot without a person, and it holds only its endpoint key. The app restarts its
audio pipeline when its frames stop or its level stays flat, re-arms the microphone after every
session, reports a heartbeat to the hub every 30 s, and accepts the hub's signed restart and
reboot commands. A web page or the PWA is never an always-on endpoint: browsers stop capture when
the screen turns off or the app leaves the foreground. iPhones are not supported as terminals.

_Approved 2026-11-27 by ZK (mobile-pwa question 2, Decision 1 and Decision 2; the
text of question 2 § 7.2; relayed by voice-mgr)._

_Approved 2026-12-04 by ZK (mobile-pwa q2 points)._

- The app is written in Kotlin, with no WebView in the audio path. A WebView may show the hub's
  endpoint page on a phone with a screen; it never owns the microphone.
- The hub is configurable: the app takes the hub's URL at pairing, and is not tied to one hub.
- The phone stays on its charger. The heartbeat carries the charging state, whether the charge
  cap holds, the battery level and its temperature. The hub alerts when a terminal stops
  charging, which usually means a power cut or an unplugged charger, with the battery's
  estimated time left, and warns above a set battery temperature
  (`[voice.terminals] max_battery_temp_c`, default 45). When power returns before the battery drains,
  nothing is needed; after a full drain, the phone is powered on by hand.
- The charge cap is the phone's own (for example, Battery Defender on a Pixel), checked on each
  phone; no custom ROM.

From the operator's request that the terminal listen with the screen off (2026-11-29). _Approved 2026-12-01 by ZK (mobile-pwa approvals, relayed by voice-mgr)._

- **The screen is off unless needed.** The microphone service keeps capturing with the screen
  off; only its start needs a visible app. So Home starts the service while visible, at boot and
  after a restart, and then turns the screen off (`DevicePolicyManager.lockNow()`). Stay-on while
  plugged in is off, and a wake (a touch, the power button) turns the screen off again after the
  screen timeout (`[voice.terminals] screen_off_secs`, default 15). The hub sends both settings to
  its terminals; a user's own values belong in that user's hub configuration.
  Since the phone has no screen lock, a wake shows Home at once.
- **The screen is used for:** a pairing code, an error the terminal cannot report to the hub, and
  a deliberate wake.
- **The service keeps the CPU awake** with a partial wake lock while it listens.

_Approved 2026-12-07 by ZK (mobile-pwa, Phone-PWA design from the plan)._

- **Provisioning.** The phone's owner removes its screen lock and its accounts (the apps that own
  an account are uninstalled), and the app is installed and made Device Owner over USB
  (`dpm set-device-owner`). No factory reset is needed.
- **What the Device Owner sets.** Lock Task for the app alone, keeping only the power menu, so a
  person can still switch the phone off; the app as the persistent Home activity; the app exempt
  from battery optimisation; system updates installed only in a nightly window (03:00 to 05:00
  by default); and the restrictions that keep a person at the phone from booting past the app or
  wiping it: no safe boot, no factory reset and no system error dialogs.
- **Boot.** Nothing starts the microphone service at boot. Boot brings up Home, and Home starts
  the service while it is visible.
- **The self-test.** The app restarts its audio pipeline when no frame has arrived for 30 s, or
  when the level has stayed below a silence floor for 3 minutes while listening. That is
  shorter than the 5 minutes after which the hub reports a terminal deaf
  ([Voice-Apps.md](Voice-Apps.md#voice-endpoints)), so the app tries its own restart before the
  operator is alerted.

### The listening indicator

**Proposed (for operator approval, 2026-12-10; replaces "The screen is off unless needed" and "The
screen is used for" above, and "keeping only the power menu" in what the Device Owner sets):**
privacy finding #139b
([record](../issues/2026-12-10-the-android-terminal-listens-with-its-screen-off-and-no-listening-indicator-which-voice-apps-forbids.org)).
The terminal listens with its screen off and shows no indicator. Home
turns the screen off seconds after it starts the microphone service, and Lock Task keeps only the
power menu, which hides the status bar's notification icons. The app also neither declares nor
holds `POST_NOTIFICATIONS`, and without it Android 13 and later list a foreground service's
notification in the Task Manager only, not in the notification drawer. Nobody in the room can tell
that the phone listens. [Voice Apps → Voice Endpoints](Voice-Apps.md#voice-endpoints) forbids
that: a device with a screen shows a persistent listening mark, and no audio is captured without a
visible indicator. So the terminal never listens without one:

- **No screen-off listening.** The service captures only while the display is on and Home shows
  its listening mark. When the display goes off anyway (the power button, a system timeout, Home
  failing), the service stops capture within 1 s, clears its rolling buffer and holds no
  microphone. It reads the display's state (`Display.getState()`), woken by an `ACTION_SCREEN_OFF`
  receiver registered at run time, since a manifest cannot declare one. A wake shows Home, and
  capture resumes with the mark showing. Meanwhile the heartbeat says that the terminal does not
  listen because its screen is off, and the hub raises it
  ([Voice Apps → Health](Voice-Apps.md#health)) rather than taking it for deaf or quiet. The
  self-test above does not count the time the screen is off: it never restarts a pipeline that
  stopped for that reason, since a restart would capture with the screen off.
- **The listening screen.** While it listens, Home keeps the screen on (`FLAG_KEEP_SCREEN_ON`) at
  its lowest brightness (`screenBrightness = BRIGHTNESS_OVERRIDE_OFF`), black but for the listening
  mark: a microphone glyph and the word "Listening", which moves a little every minute so that an
  OLED panel does not burn in. It is the nearest thing to a dark screen that still shows the mark.
  `[voice.terminals] screen_off_secs` no longer applies while it listens. The phone stays on its
  charger, as before.
- **The notification is visible.** The app's manifest declares `POST_NOTIFICATIONS`
  (`<uses-permission android:name="android.permission.POST_NOTIFICATIONS"/>`), and the Device Owner
  grants it (`setPermissionGrantState`), which it can do only for a permission the manifest
  declares. Lock Task keeps the status bar's system icons and notification icons
  (`LOCK_TASK_FEATURE_SYSTEM_INFO`, and `LOCK_TASK_FEATURE_NOTIFICATIONS`, which needs
  `LOCK_TASK_FEATURE_HOME`; Home is the app itself, so the Home button stays in it). Android's own
  microphone indicator and the service's ongoing "Listening" notification then show above Home.
  Posted by a device policy controller, the notification stays non-dismissable on Android 14.
  Quick Settings stay disabled in Lock Task.
- **The screen is used for:** the listening mark, a pairing code, an error the terminal cannot
  report to the hub, and a deliberate wake.

Sources: [`setLockTaskFeatures`](<https://developer.android.com/reference/android/app/admin/DevicePolicyManager#setLockTaskFeatures(android.content.ComponentName,%20int)>),
[Lock task mode → Customize the UI](https://developer.android.com/work/dpc/dedicated-devices/lock-task-mode#customize-ui),
[the notification permission's exemptions](https://developer.android.com/develop/ui/views/notifications/notification-permission#exemptions),
[Android 14's non-dismissable notifications](https://developer.android.com/about/versions/14/behavior-changes-all#non-dismissable-notifications),
[`ACTION_SCREEN_OFF`](https://developer.android.com/reference/android/content/Intent#ACTION_SCREEN_OFF),
[keeping the screen on](https://developer.android.com/develop/background-work/background-tasks/awake/screen-on)
and [privacy indicators](https://source.android.com/docs/core/permissions/privacy-indicators).
That a device owner may grant `POST_NOTIFICATIONS` to itself, and that Android's microphone
indicator shows in Lock Task, follow from those pages and the platform source but no page says
them; P2c checks both on each phone model.

**Acceptance criteria** (Proposed, #139b):

- **P2a, no capture with the screen off.** On a phone or an emulator with the app as Device
  Owner, turning the display off while the service listens leaves no active recording
  (`AudioManager.getActiveRecordingConfigurations()` is empty) within 1 s, and the heartbeat says
  why; turning it on with Home in front resumes capture. The control: with the display on,
  capture runs throughout.
- **P2b, the mark whenever capture runs.** Through a run that starts, wakes, sleeps and restarts
  the service, every sample in which the service captures has the display on and Home in front
  with its listening mark.
- **P2c, the notification is visible.** On each phone model used as a terminal, after
  provisioning: the app's manifest declares `POST_NOTIFICATIONS` and it is granted; the Lock Task
  features include system info, notifications and Home; and while the service captures, its
  notification is among the active notifications and both it and Android's microphone indicator
  show in the status bar (a UI Automator check of the screen).
- **P2d, the policy without a phone.** The terminal's policy, tested on the JVM, never turns the
  screen off while capture is enabled and holds the three Lock Task features and the permission
  grant, and the app's merged manifest declares `POST_NOTIFICATIONS`. The mutation that restores
  "start the service, then turn the screen off" fails it, and so does removing the declaration.

The questions left to the owner (the screen, which reverses the operator's approved request, and
the two inferred Android points) are listed in
[Voice Apps → Open decisions for the owner](Voice-Apps.md#open-decisions-for-the-owner).

## Cross-References

- [Communication-Channels.md](Communication-Channels.md#rough-notes) — rough notes.
- [Voice-Dictation-Intents.md](Voice-Dictation-Intents.md#distilling-notes) — distilling notes.
- [Notification-Routing.md](Notification-Routing.md) — the Push sink.
- [Voice-Channel.md](Voice-Channel.md) — calls.
- [REST-Service/API.md](REST-Service/API.md) § Voice Input, TTS, and Calls — the notes endpoints.
