# Deciding approval requests and opening their pages

An agent that wants to take a step it holds no capability for (send a first
message to a seller, accept an offer, pay) raises an **approval request** and
waits. This guide describes what Agent Harbor asks of the person who decides
it, and why an agent running on the same machine cannot decide it in their
place. The requirements are in `specs/Interactive-Login-Requests.md`
(APR-AREQ1 to APR-AREQ6).

## What you are asked for

On a local daemon (single-user, with or without REST authentication), three
actions are yours alone:

- deciding a request (approve, edit and approve, reject);
- opening its prepared page (the "surface" of a payment, identity or address
  step);
- watching and driving that page through the remote view (`/novnc/<id>/…`),
  and keeping it alive while you do (the surface heartbeat).

Each needs two things together:

1. **A signed-in Agent Harbor UI**: the desktop app, or the WebUI opened with
   `ah webui --open`. Its credential is minted only over the daemon's control
   socket or by a WebUI sign-in; an agent in its sandbox cannot obtain or read
   one. A bare `curl` to the daemon's port carries none and is refused, even on
   a daemon with REST authentication off.
2. **Your operating system's confirmation, for that request.** The first time
   you decide a request or open its page from a UI, the daemon asks the
   operating system to confirm it is you (macOS and Windows show which
   request; polkit's dialog on Linux shows the action's fixed message, and
   the request is the one the UI you used is showing):
   - macOS: Touch ID, an Apple Watch or your login password
     (LocalAuthentication);
   - Windows: Windows Hello;
   - Linux: your own password, asked by your desktop's polkit authentication
     agent (see below).

   The confirmation belongs to that request and that UI only, and lasts ten
   minutes: long enough to open the page, complete the step and decide. It
   ends when the request is decided, withdrawn or expires, and when the daemon
   restarts. It is kept in the daemon's memory only. The remote view and the
   heartbeat never ask; they work only after the page was opened with a
   confirmation.

Every refused attempt names APR-AREQ6. A refused decision or page opening is
recorded in the request's audit trail; a refused remote-view connection or
heartbeat goes to the daemon's audit log (`ah_audit` events
`novnc_person_credential_refused` and `person_credential_refused`), so a
retrying viewer cannot grow the request's record.

A hosted (multi-tenant) deployment has no operating system of yours to ask.
There a decision is still told from an agent's by the credential the server
validated, and such a deployment does not offer the payment capability.

## Linux: installing the polkit action

polkit asks only for actions it knows. The Linux packages (`.deb`, `.rpm`,
Arch and Alpine, and the Nix package's `share/polkit-1/actions`) install
`packaging/linux/polkit/org.agentharbor.approval.policy` into
`/usr/share/polkit-1/actions/`. On NixOS, list the Agent Harbor package in
`environment.systemPackages` so polkit reads it; with a build from source,
copy the file there yourself. The action says `auth_self`: your own password,
every time. Until it is installed, a Linux daemon cannot confirm you, so
approval requests cannot be decided or their pages opened there, and the
payment capability cannot be granted.

On Wayland no other program can read or type into the polkit dialog. On X11 a
program running as you could in principle drive it; the step-up of
`specs/Sensitive-Store-Key-Custody.md` records the same limit.

## The payment capability

A session can be granted the payment capability (Agent Harbor fills a payment
from the vault within the grant's caps) only on a deployment where the person
credential works: a single-user daemon whose host can confirm the person.
Elsewhere, a grant of it, or a workspace default or capability profile that
includes it, is refused with a message naming APR-AREQ6, and a payment grant
recorded earlier covers nothing: the person pays on the prepared page.
Capability ceilings may still name it.

Where it can be granted, only you grant it. A session holding it pays a covered
request without anyone deciding that request, so granting it, or making it a
workspace default, needs the same two things as a decision: a signed-in UI's
credential, and your operating system's confirmation, asked for every grant.
Any other capability grant, and any change to a capability policy, needs the
signed-in UI's credential on a local daemon, with or without REST
authentication: a grant lets a session act without asking you each time.

## How the prepared page is driven

The page runs in a real Chromium that the daemon drives over the browser's
**debugging pipe** (`--remote-debugging-pipe`, file descriptors 3 and 4): the
daemon creates the pipe, hands the browser's ends to `ah desktop login-session
--approval-surface --cdp-pipe`, which shows the browser in its nested display,
and keeps its own ends. The browser opens no debugging port and writes no
`DevToolsActivePort` file, so no other process on the machine can attach to
it. An agent's actions reach the page only through the guarded
`POST /api/v1/approval-requests/<id>/surface/actions`, which never types into
payment, identity or address fields.

If the browser window is closed or the daemon restarts, the daemon no longer
holds the pipe; the next heartbeat from your open page replaces the surface.

The remote view has no port either. The surface's VNC server (`wayvnc
--unix-socket`) and its noVNC bridge (`websockify --unix-listen`) listen on
Unix sockets in a directory of the request's own,
`$XDG_RUNTIME_DIR/ah-approval-surfaces/<id>/`, which only your user can enter
(mode `0700`); the daemon refuses to start a surface without such a directory,
and its `/novnc/<id>/…` proxy forwards an approval request's page to that
socket alone. Other users of the machine cannot connect to it, and an agent's
sandbox hides your runtime directory whole, so the credentialed proxy is the
only way in. The bridge serves the noVNC client from the `novnc` package's web
directory (found beside the `novnc` launcher on `PATH`, or set
`AH_NOVNC_WEB_ROOT`).

## Known limits

- A program running unsandboxed as you can enter your own runtime directory,
  so it can connect to the surface's sockets (and to its nested display)
  without the daemon's proxy, as it can read your files and the memory of
  your other programs where the system allows it. A per-user daemon cannot
  contain such a program; run agents in their sandbox.
- A program running unsandboxed as you that gets hold of a UI credential (it
  can read your files and may be able to read other programs' memory) can
  raise the operating system's prompt, though not answer it. Confirm only a
  prompt that follows something you just did in an Agent Harbor UI; on macOS
  and Windows the prompt also names the request. A prompt the daemon stops
  waiting for (after two minutes, or when the page that asked goes away) is
  withdrawn.
