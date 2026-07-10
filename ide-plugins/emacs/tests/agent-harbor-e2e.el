;;; agent-harbor-e2e.el --- Batch helpers for Agent Harbor E2E tests -*- lexical-binding: t; -*-

;; Copyright 2026 Schelling Point Labs Inc
;; SPDX-License-Identifier: AGPL-3.0-only

;;; Code:

(require 'cl-lib)
(require 'json)
(require 'agent-harbor)
(require 'agent-harbor-scm)

(declare-function magit-refresh "ext:magit")
(declare-function magit-status-setup-buffer "ext:magit")

(defun agent-harbor-e2e--configure ()
  "Configure short polling for batch E2E tests.

The probe and REST timeouts are deliberately generous (5 s) to
absorb the daemon-side scheduling jitter that the full
`just test-rust' parallel matrix exposes — see
ide-plugins/emacs/agent-harbor-rest.el and agent-harbor-daemon.el
for the matching rationale.  The polling interval stays aggressive
(100 ms) so the wait loops still converge quickly when the daemon
is responsive.

Retries are disabled inside the e2e harness: the wait-state loop
already re-runs every 100 ms with a fresh refresh, so per-call
retries (which would multiply the worst-case wall clock by ~4×)
would only make the wait deadline fire later and cause the outer
`scenario_emacs_*' harness to hit its 90 s subprocess timeout."
  (setq agent-harbor-daemon-poll-interval 0.1)
  (setq agent-harbor-daemon-probe-timeout 5.0)
  (setq agent-harbor-rest-timeout 5)
  (setq agent-harbor-rest-retry-delays nil)
  (setq agent-harbor-sidebar-refresh-interval 0.2))

(defmacro agent-harbor-e2e--with-manual-refresh (&rest body)
  "Run BODY with production sidebar timers disabled.

Batch tests drive refreshes synchronously.  Production entry points such as
`agent-harbor-sidebar-open' and Org link dispatch normally install repeating
timers; allowing those timers to run inside `sleep-for' or
`accept-process-output' can starve the bounded wait loops below."
  `(cl-letf (((symbol-function 'agent-harbor-sidebar-start-refresh) (lambda () nil))
             ((symbol-function 'agent-harbor-daemon-start-monitor) (lambda () nil)))
     ,@body))

(defun agent-harbor-e2e--open-without-timers ()
  "Open the sidebar while keeping refresh under test control."
  (agent-harbor-e2e--with-manual-refresh
   (agent-harbor)))

(defun agent-harbor-e2e-wait-single (task-id expected-file timeout)
  "Return sidebar state after TASK-ID reaches completed with EXPECTED-FILE.

Pins the sidebar's focused task to TASK-ID for the lifetime of the wait so
multi-task scenarios (e.g. the AgentHarbor manager spawns sub-tasks that
sort ahead of the manager in the daemon's `created_at DESC' ordering)
cannot drift the selection onto a sibling task between refreshes — the
`agent-harbor-sidebar-refresh' fallback at line 654 of
`agent-harbor-sidebar.el' otherwise replaces `--selected-task-id' with
`(car tasks)' whenever the requested task is briefly absent.  The pin is
the load-bearing change for `run_emacs_stream_states': without it,
`agent-harbor-sidebar-select-stream' would later see the wrong task's
session list and surface as `Session is not part of the selected task'.

The original convergence predicate (including `sseEventCount > 0') is
preserved verbatim, and a timeout still returns the last observed state
silently rather than signalling an error: that matches the long-standing
contract callers like `scenario_emacs_renders_single_task' rely on, and
asserting the SSE-event ingress here would force every multi-task
scenario whose executor has fully drained before the panel subscribes
(no live events left to replay) to redundantly time out.  Convergence
failures still surface downstream — `selectedTaskId' assertions in
`scenario_emacs_renders_single_task' and `select-stream' membership
checks in `run_emacs_stream_states' — but with the right focused task
guaranteed."
  (agent-harbor-e2e--configure)
  (let ((state nil))
    (unwind-protect
        (progn
          (agent-harbor-e2e--open-without-timers)
          (setq agent-harbor-sidebar--selected-task-id task-id)
          (let ((deadline (+ (float-time) timeout)))
            (while (< (float-time) deadline)
              (accept-process-output nil 0.1)
              (sleep-for 0.1)
              (setq agent-harbor-sidebar--selected-task-id task-id)
              (agent-harbor-sidebar-refresh)
              ;; Re-pin after the refresh too: when the target task is not
              ;; yet visible to the daemon's task list,
              ;; `agent-harbor-sidebar-refresh' falls back to
              ;; `(car tasks)' (newest task first under `ORDER BY
              ;; created_at DESC') and we would otherwise observe a
              ;; sibling task as the focused one for the remainder of the
              ;; wait.
              (setq agent-harbor-sidebar--selected-task-id task-id)
              (agent-harbor-sidebar-render)
              (setq state (agent-harbor-test-side-panel-state))
              (when (and (equal (alist-get 'selectedTaskId state) task-id)
                         (equal (alist-get 'focusedStatus state) "completed")
                         (> (or (alist-get 'timelineEventCount state) 0) 0)
                         (> (or (alist-get 'sseEventCount state) 0) 0)
                         (member expected-file
                                 (append (alist-get 'modifiedFiles state) nil)))
                (setq deadline 0))))
          state)
      (agent-harbor-sidebar-stop-refresh)
      (agent-harbor-daemon-stop-monitor))))

(defun agent-harbor-e2e-wait-single-stable (task-id expected-file timeout
                                                     &optional expected-count)
  "Like `agent-harbor-e2e-wait-single' but wait for the timeline to settle.

`agent-harbor-e2e-wait-single' returns on the first refresh where the
sidebar reports TASK-ID completed with EXPECTED-FILE present.  Under
full-workspace load that first terminal frame is captured mid-fan-out:
the AgentHarbor executor keeps draining sub-agent events (reviewer /
supervisor child sessions wrapping their events into the parent session)
into the daemon's history for several hundred milliseconds after the
manager session flips to \"completed\".  A caller that then compares the
panel's `timelineEventCount' against a freshly re-queried daemon
`total_events' (e.g. `scenario_emacs_renders_single_task') races that
fan-out and observes a transient mismatch.

When EXPECTED-COUNT is non-nil the caller has already settled the daemon
history and knows the terminal event count; this helper then refreshes
until the panel's `timelineEventCount' reaches EXPECTED-COUNT (and holds
there for a couple of ticks), guaranteeing the returned snapshot agrees
with the daemon count the caller will assert against.  When it is nil the
helper instead waits until `timelineEventCount' stops *growing* for
`stable-target' consecutive ticks (~500 ms quiet window).  Either way the
terminal/file assertions are unchanged — only the return point moves from
the first terminal frame to the converged one, and a timeout still returns
the last observed state so convergence failures surface downstream as the
caller's `selectedTaskId'/`timelineEventCount' assertions."
  (agent-harbor-e2e--configure)
  (let ((state nil)
        (stable-target 5))
    (unwind-protect
        (progn
          (agent-harbor-e2e--open-without-timers)
          (setq agent-harbor-sidebar--selected-task-id task-id)
          (let ((deadline (+ (float-time) timeout))
                (last-count -1)
                (stable 0))
            (while (< (float-time) deadline)
              (accept-process-output nil 0.1)
              (sleep-for 0.1)
              ;; Re-pin the focused task before and after each refresh for the
              ;; same reason as `agent-harbor-e2e-wait-single': a briefly-absent
              ;; task list otherwise drifts the selection onto `(car tasks)'.
              (setq agent-harbor-sidebar--selected-task-id task-id)
              (agent-harbor-sidebar-refresh)
              (setq agent-harbor-sidebar--selected-task-id task-id)
              (agent-harbor-sidebar-render)
              (setq state (agent-harbor-test-side-panel-state))
              (let ((terminal
                     (and (equal (alist-get 'selectedTaskId state) task-id)
                          (equal (alist-get 'focusedStatus state) "completed")
                          (> (or (alist-get 'timelineEventCount state) 0) 0)
                          (> (or (alist-get 'sseEventCount state) 0) 0)
                          (member expected-file
                                  (append (alist-get 'modifiedFiles state) nil)))))
                (if (not terminal)
                    (setq stable 0)
                  (let ((count (or (alist-get 'timelineEventCount state) 0)))
                    (cond
                     (expected-count
                      ;; Converge to the daemon's settled count: keep refreshing
                      ;; until the panel catches up to it, then require a short
                      ;; hold so the snapshot is not captured on the very tick it
                      ;; first reaches the target.
                      (if (>= count expected-count)
                          (setq stable (1+ stable))
                        (setq stable 0))
                      (when (>= stable 2)
                        (setq deadline 0)))
                     (t
                      ;; No target supplied: settle on the panel's own plateau.
                      (if (= count last-count)
                          (setq stable (1+ stable))
                        (setq stable 0))
                      (setq last-count count)
                      (when (>= stable stable-target)
                        (setq deadline 0))))))))
            state))
      (agent-harbor-sidebar-stop-refresh)
      (agent-harbor-daemon-stop-monitor))))

(defun agent-harbor-e2e-dropdown-select (first-task-id second-task-id timeout)
  "Exercise collapsed accordion completion from FIRST-TASK-ID to SECOND-TASK-ID."
  (agent-harbor-e2e--configure)
  (let ((payload nil))
    (cl-letf (((symbol-function 'agent-harbor-sidebar--start-sse) (lambda (_session-id) nil)))
      (unwind-protect
          (progn
            (agent-harbor-e2e--open-without-timers)
            (let ((deadline (+ (float-time) timeout)))
              (while (< (float-time) deadline)
                (accept-process-output nil 0.1)
                (sleep-for 0.1)
                (agent-harbor-sidebar-refresh)
                (let* ((state (agent-harbor-test-side-panel-state))
                       (ids (mapcar
                             (lambda (task) (alist-get 'id task))
                             (append (alist-get 'tasks state) nil))))
                  (when (and (member first-task-id ids)
                             (member second-task-id ids))
                    (setq deadline 0)))))
            (setq agent-harbor-sidebar--selected-task-id first-task-id)
            (setq agent-harbor-sidebar--accordion-collapsed-p t)
            (agent-harbor-sidebar-render)
            (let ((before (agent-harbor-test-side-panel-state))
                  (selected (agent-harbor-sidebar-test-select-task second-task-id)))
              (accept-process-output nil 0.1)
              (setq payload
                    `((selectedByCompletion . ,selected)
                      (before . ,before)
                      (after . ,(agent-harbor-test-side-panel-state))))))
      (agent-harbor-sidebar-stop-refresh)
      (agent-harbor-daemon-stop-monitor))
    payload)))

(defun agent-harbor-e2e--state-has-timeline-text-p (state needle)
  "Return non-nil when STATE timeline cards contain NEEDLE."
  (cl-some
   (lambda (card)
     (string-match-p (regexp-quote needle)
                     (or (alist-get 'text card) "")))
   (append (alist-get 'timelineCards state) nil)))

(defun agent-harbor-e2e--state-timeline-session-only-p (state session-id)
  "Return non-nil when STATE timeline cards all belong to SESSION-ID."
  (let ((cards (append (alist-get 'timelineCards state) nil)))
    (and cards
         (cl-every
          (lambda (card)
            (equal (alist-get 'sessionId card) session-id))
          cards))))

(defun agent-harbor-e2e--wait-state (timeout predicate)
  "Refresh until PREDICATE accepts sidebar state or TIMEOUT expires."
  (let ((deadline (+ (float-time) timeout))
        state)
    (while (< (float-time) deadline)
      (accept-process-output nil 0.1)
      (sleep-for 0.1)
      (agent-harbor-sidebar-refresh)
      (setq state (agent-harbor-test-side-panel-state))
      (when (funcall predicate state)
        (setq deadline 0)))
    state))

(defun agent-harbor-e2e--wait-state-stable (timeout predicate count-fn)
  "Refresh until PREDICATE accepts state and COUNT-FN settles, or TIMEOUT expires.

Like `agent-harbor-e2e--wait-state', but once PREDICATE first accepts a
state this keeps refreshing until the integer returned by COUNT-FN stops
changing for five consecutive ticks (~500 ms quiet window).  That bridges
the asynchronous sub-agent fan-out window during which a card may already
be present (so PREDICATE accepts) while the surrounding timeline is still
growing and could reshuffle the card list on the next refresh.  Returns
the last observed accepting state; if the quiet window is never reached
before TIMEOUT it still returns the most recent accepting state rather
than nil, preserving the single-frame contract for callers that only need
the card to be present."
  (let ((deadline (+ (float-time) timeout))
        (last-count -1)
        (stable 0)
        accepted
        state)
    (while (< (float-time) deadline)
      (accept-process-output nil 0.1)
      (sleep-for 0.1)
      (agent-harbor-sidebar-refresh)
      (setq state (agent-harbor-test-side-panel-state))
      (if (not (funcall predicate state))
          (setq stable 0)
        (setq accepted state)
        (let ((count (funcall count-fn state)))
          (if (= count last-count)
              (setq stable (1+ stable))
            (setq stable 0))
          (setq last-count count)
          (when (>= stable 5)
            (setq deadline 0)))))
    (or accepted state)))

(defun agent-harbor-e2e-wait-selected-stream (task-id session-id timeout)
  "Select SESSION-ID for TASK-ID and wait for its timeline to hydrate.

`agent-harbor-sidebar-select-stream' re-renders immediately from the
currently cached state.  The selected stream's history can still be resolving
from the async refresh fan-out, so batch e2e callers must pump refreshes before
sampling the side-panel state."
  (let ((deadline (+ (float-time) timeout))
        (last-count -1)
        (stable 0)
        state)
    (setq agent-harbor-sidebar--selected-task-id task-id)
    (agent-harbor-sidebar-select-stream session-id)
    (while (< (float-time) deadline)
      (accept-process-output nil 0.1)
      (sleep-for 0.1)
      (setq agent-harbor-sidebar--selected-task-id task-id
            agent-harbor-sidebar--selected-stream-session-id session-id)
      (agent-harbor-sidebar-refresh)
      (setq agent-harbor-sidebar--selected-task-id task-id
            agent-harbor-sidebar--selected-stream-session-id session-id)
      (agent-harbor-sidebar-render)
      (setq state (agent-harbor-test-side-panel-state))
      (let ((count (or (alist-get 'timelineEventCount state) 0)))
        (if (and (equal (alist-get 'selectedTaskId state) task-id)
                 (equal (alist-get 'selectedSessionId state) session-id)
                 (> count 0)
                 (agent-harbor-e2e--state-timeline-session-only-p state session-id)
                 (= count last-count))
            (setq stable (1+ stable))
          (setq stable 0))
        (setq last-count count)
        (when (>= stable 5)
          (setq deadline 0))))
    state))

(defun agent-harbor-e2e-create-task-from-entry
    (prompt title workspace branch model acp-binary acp-args llm-base-url timeout)
  "Create a task through the Emacs task-entry buffer and return sidebar state."
  (agent-harbor-e2e--configure)
  (let ((payload nil))
    (agent-harbor-e2e--with-manual-refresh
     (unwind-protect
         (progn
           (setq agent-harbor-task-entry-agent-type "acp")
           (setq agent-harbor-task-entry-agent-version "latest")
           (setq agent-harbor-task-entry-model model)
           (setq agent-harbor-task-entry-agent-count 1)
           (setq agent-harbor-task-entry-working-copy-mode "in_place")
           (setq agent-harbor-task-entry-task-executor-engine "agent-harbor")
           (setq agent-harbor-task-entry-acp-command-binary acp-binary)
           (setq agent-harbor-task-entry-acp-command-args (append acp-args nil))
           (setq agent-harbor-task-entry-llm-provider
                 `((apiStyle . "anthropic")
                   (baseUrl . ,llm-base-url)
                   (apiKey . "test-key-manager_agent")
                   (model . ,model)))
           (agent-harbor-e2e--open-without-timers)
           (let ((buffer (agent-harbor-task-entry-open)))
             (with-current-buffer buffer
               (agent-harbor-task-entry-set-field 'prompt prompt)
               (agent-harbor-task-entry-set-field 'title title)
               (agent-harbor-task-entry-set-field 'workspace workspace)
               (agent-harbor-task-entry-set-field 'branch branch)
               (agent-harbor-task-entry-set-field 'agent-type "acp")
               (agent-harbor-task-entry-set-field 'model model)
               (agent-harbor-task-entry-set-field 'agent-count 1)
               (let* ((created (agent-harbor-task-entry-submit))
                      (task-id (alist-get 'taskId created))
                      (state (agent-harbor-e2e--wait-state
                              timeout
                              (lambda (candidate)
                                (and (equal (alist-get 'selectedTaskId candidate) task-id)
                                     (> (or (alist-get 'timelineEventCount candidate) 0) 0))))))
                 (setq payload `((created . ,created)
                                 (state . ,state)))))))
       (agent-harbor-sidebar-stop-refresh)
       (agent-harbor-daemon-stop-monitor)))
    payload))

(defun agent-harbor-e2e-wait-task-text (task-id text-snippet timeout)
  "Wait until TASK-ID is selected and its timeline contains TEXT-SNIPPET."
  (agent-harbor-e2e--configure)
  (let ((state nil))
    (agent-harbor-e2e--with-manual-refresh
     (unwind-protect
         (progn
           (agent-harbor-sidebar-stop-refresh)
           (agent-harbor-daemon-stop-monitor)
           (agent-harbor-e2e--open-without-timers)
           (setq agent-harbor-sidebar--selected-task-id task-id)
           (setq state
                 (agent-harbor-e2e--wait-state
                  timeout
                  (lambda (candidate)
                    (and (equal (alist-get 'selectedTaskId candidate) task-id)
                         (alist-get 'selectedSessionId candidate)
                         (agent-harbor-e2e--state-has-timeline-text-p
                          candidate text-snippet)))))
           state)
       (agent-harbor-sidebar-stop-refresh)
       (agent-harbor-daemon-stop-monitor)))))

(defun agent-harbor-e2e-open-cross-task-preview
    (focused-task-id preview-uri timeout)
  "Open PREVIEW-URI while FOCUSED-TASK-ID remains selected."
  (agent-harbor-e2e--configure)
  (let (payload)
    (unwind-protect
        (progn
          (agent-harbor-e2e--open-without-timers)
          (setq agent-harbor-sidebar--selected-task-id focused-task-id)
          (let* ((state-before
                  (agent-harbor-e2e--wait-state-stable
                   timeout
                   (lambda (state)
                     (and (equal (alist-get 'selectedTaskId state) focused-task-id)
                          (cl-some
                           (lambda (card)
                             (equal (alist-get 'previewUri card) preview-uri))
                           (append (alist-get 'timelineCards state) nil))))
                   (lambda (state)
                     ;; Settle on the focused task's full timeline so the
                     ;; previewUri-bearing card we drive next cannot be
                     ;; reshuffled by a still-arriving fan-out burst.
                     (or (alist-get 'timelineEventCount state) 0))))
                 (card (cl-find preview-uri
                                (append (alist-get 'timelineCards state-before) nil)
                                :key (lambda (candidate)
                                       (alist-get 'previewUri candidate))
                                :test #'equal)))
            (unless state-before
              (error "preview card %s did not appear for focused task %s"
                     preview-uri focused-task-id))
            (unless card
              (error "preview card disappeared for %s; cards=%s"
                     preview-uri
                     (mapcar
                      (lambda (candidate)
                        (list (alist-get 'type candidate)
                              (alist-get 'sessionId candidate)
                              (alist-get 'previewUri candidate)
                              (alist-get 'text candidate)))
                      (append (alist-get 'timelineCards state-before) nil))))
            (agent-harbor-sidebar--open-card-preview card)
            (setq payload
                  `((before . ,state-before)
                    (preview . ,(agent-harbor-test-cross-task-preview-state))
                    (after . ,(agent-harbor-test-side-panel-state))))))
      (agent-harbor-sidebar-stop-refresh)
      (agent-harbor-daemon-stop-monitor))
    payload))

(defun agent-harbor-e2e-wait-feedback (task-id feedback-id question-snippet timeout)
  "Wait for TASK-ID FEEDBACK-ID to be visible as pending in the sidebar."
  (agent-harbor-e2e--configure)
  (let ((state nil))
    (unwind-protect
        (progn
          (agent-harbor-e2e--open-without-timers)
          (setq agent-harbor-sidebar--selected-task-id task-id)
          (setq state
                (agent-harbor-e2e--wait-state
                 timeout
                 (lambda (candidate)
                   (let ((banner (alist-get 'feedbackBanner candidate)))
                     (and (member task-id
                                  (append (alist-get 'pendingFeedbackTaskIds candidate) nil))
                          (equal (alist-get 'feedbackId banner) feedback-id)
                          (string-match-p (regexp-quote question-snippet)
                                          (or (alist-get 'question banner) ""))
                          (alist-get 'replyOverlay candidate))))))
          state)
      (agent-harbor-sidebar-stop-refresh)
      (agent-harbor-daemon-stop-monitor))))

(defun agent-harbor-e2e-feedback-quick-approve
    (task-id feedback-id question-snippet response-text timeout)
  "Wait for feedback, approve it through the quick action, and return states."
  (agent-harbor-e2e--configure)
  (let ((payload nil))
    (unwind-protect
        (progn
          (agent-harbor-e2e--open-without-timers)
          (setq agent-harbor-sidebar--selected-task-id task-id)
          (let ((pending (agent-harbor-e2e--wait-state
                          timeout
                          (lambda (candidate)
                            (let ((banner (alist-get 'feedbackBanner candidate)))
                              (and (equal (alist-get 'feedbackId banner) feedback-id)
                                   (string-match-p (regexp-quote question-snippet)
                                                   (or (alist-get 'question banner) ""))
                                   (member "reply-quick-approve"
                                           (append (alist-get 'quickActionIds candidate) nil))))))))
            (agent-harbor-reply-quick-approve response-text)
            (let ((after (agent-harbor-e2e--wait-state
                          timeout
                          (lambda (candidate)
                            (and (equal (alist-get 'selectedTaskId candidate) task-id)
                                 (equal (alist-get 'focusedStatus candidate) "completed")
                                 (not (member task-id
                                              (append (alist-get 'pendingFeedbackTaskIds candidate)
                                                      nil))))))))
              (setq payload `((pending . ,pending)
                              (after . ,after))))))
      (agent-harbor-sidebar-stop-refresh)
      (agent-harbor-daemon-stop-monitor))
    payload))

(defun agent-harbor-e2e-feedback-popup-submit
    (task-id feedback-id question-snippet response-text timeout)
  "Submit RESPONSE-TEXT via the multi-line popup after feedback appears."
  (agent-harbor-e2e--configure)
  (let ((payload nil))
    (unwind-protect
        (progn
          (agent-harbor-e2e--open-without-timers)
          (setq agent-harbor-sidebar--selected-task-id task-id)
          (let ((pending (agent-harbor-e2e--wait-state
                          timeout
                          (lambda (candidate)
                            (let ((banner (alist-get 'feedbackBanner candidate)))
                              (and (equal (alist-get 'feedbackId banner) feedback-id)
                                   (string-match-p (regexp-quote question-snippet)
                                                   (or (alist-get 'question banner) ""))))))))
            (let ((buffer (agent-harbor-reply-open-popup)))
              (with-current-buffer buffer
                (erase-buffer)
                (insert response-text)
                (agent-harbor-reply-popup-submit)))
            (let ((after (agent-harbor-e2e--wait-state
                          timeout
                          (lambda (candidate)
                            (and (equal (alist-get 'selectedTaskId candidate) task-id)
                                 (equal (alist-get 'focusedStatus candidate) "completed"))))))
              (setq payload `((pending . ,pending)
                              (after . ,after))))))
      (agent-harbor-sidebar-stop-refresh)
      (agent-harbor-daemon-stop-monitor))
    payload))

(defun agent-harbor-e2e--magit-status-state (root session-id expected-file timeout)
  "Open real Magit status for ROOT and return Agent Harbor state."
  (unless (require 'magit nil t)
    (error "Magit is unavailable in the Emacs test environment"))
  (agent-harbor-e2e--configure)
  (let (state buffer-text row-files point-file)
    (unwind-protect
        (progn
          (agent-harbor-daemon-refresh)
          (let ((deadline (+ (float-time) timeout)))
            (while (< (float-time) deadline)
              (setq state (agent-harbor-scm-test-state root))
              (when (and state
                         (equal (alist-get 'sessionId state) session-id)
                         (cl-some
                          (lambda (file)
                            (equal (alist-get 'path file) expected-file))
                          (append (alist-get 'files state) nil)))
                (setq deadline 0))
              (when (> deadline 0)
                (accept-process-output nil 0.1)
                (sleep-for 0.1))))
          (let ((status-buffer nil)
                (default-directory (file-name-as-directory root)))
            (setq status-buffer (magit-status-setup-buffer root))
            (setq buffer-text
                  (with-current-buffer status-buffer
                    (magit-refresh)
                    (buffer-substring-no-properties (point-min) (point-max))))
            (with-current-buffer status-buffer
              (goto-char (point-min))
              (while (not (eobp))
                (when-let ((file (get-text-property (point) 'agent-harbor-scm-file)))
                  (push (alist-get 'path file) row-files)
                  (when (equal (alist-get 'path file) expected-file)
                    (setq point-file (alist-get 'path file))))
                (forward-line 1))))
          `((magitVersion . ,(and (fboundp 'magit-version) (magit-version)))
            (state . ,state)
            (bufferText . ,buffer-text)
            (rowFiles . ,(vconcat (nreverse row-files)))
            (pointFile . ,point-file)))
      (agent-harbor-daemon-stop-monitor))))

(defun agent-harbor-e2e--find-magit-buffer-for-root (root)
  "Return Magit status buffer for ROOT."
  (cl-find-if
   (lambda (buffer)
     (with-current-buffer buffer
       (and (boundp 'magit--default-directory)
            (equal (file-truename (file-name-as-directory
                                   (or magit--default-directory default-directory)))
                   (file-truename (file-name-as-directory root))))))
   (buffer-list)))

(defun agent-harbor-e2e--goto-agent-harbor-row (expected-file)
  "Move to EXPECTED-FILE Agent Harbor row in the current buffer."
  (goto-char (point-min))
  (catch 'found
    (while (not (eobp))
      (when-let ((file (get-text-property (point) 'agent-harbor-scm-file)))
        (when (equal (alist-get 'path file) expected-file)
          (beginning-of-line)
          (throw 'found t)))
      (forward-line 1))
    nil))

(defun agent-harbor-e2e-magit-section (root session-id expected-file timeout)
  "Return Magit status evidence for Agent Harbor section tests."
  (agent-harbor-e2e--magit-status-state root session-id expected-file timeout))

(defun agent-harbor-e2e-magit-checkpoint
    (root session-id expected-file message timeout)
  "Drive `c' and `C-c C-c' on an Agent Harbor Magit row."
  (unless (require 'magit nil t)
    (error "Magit is unavailable in the Emacs test environment"))
  (agent-harbor-e2e--configure)
  (let (before after response commit-buffer-opened status-buffer-text row-count)
    (unwind-protect
        (progn
          (setq before
                (agent-harbor-e2e--magit-status-state root session-id expected-file timeout))
          (let ((status-buffer (agent-harbor-e2e--find-magit-buffer-for-root root)))
            (unless status-buffer
              (error "Magit status buffer was not created"))
            (with-current-buffer status-buffer
              (unless (agent-harbor-e2e--goto-agent-harbor-row expected-file)
                (error "Agent Harbor Magit row for %s not found" expected-file))
              (let ((binding (key-binding (kbd "c"))))
                (unless (commandp binding)
                  (error "No command bound to c on Agent Harbor row"))
                (call-interactively binding))))
          (setq commit-buffer-opened (buffer-live-p (get-buffer "*Agent Harbor Commit*")))
          (with-current-buffer "*Agent Harbor Commit*"
            (erase-buffer)
            (insert message)
            (let ((binding (key-binding (kbd "C-c C-c"))))
              (unless (commandp binding)
                (error "No command bound to C-c C-c in Agent Harbor commit buffer"))
              (call-interactively binding)
              (setq response agent-harbor-scm-last-checkpoint-response)))
          (setq after (agent-harbor-e2e--magit-status-state root session-id expected-file timeout))
          (with-current-buffer (agent-harbor-e2e--find-magit-buffer-for-root root)
            (setq status-buffer-text (buffer-substring-no-properties (point-min) (point-max)))
            (goto-char (point-min))
            (while (not (eobp))
              (when (get-text-property (point) 'agent-harbor-scm-file)
                (setq row-count (1+ (or row-count 0))))
              (forward-line 1)))
          `((before . ,before)
            (after . ,after)
            (response . ,response)
            (commitBufferOpened . ,commit-buffer-opened)
            (statusBufferText . ,status-buffer-text)
            (rowCount . ,(or row-count 0))))
      (agent-harbor-daemon-stop-monitor))))

(defun agent-harbor-e2e-print-json (value)
  "Print VALUE between markers consumed by the Rust harness."
  (princ "AH_JSON_BEGIN\n")
  (princ (json-encode value))
  (princ "\nAH_JSON_END\n")
  (kill-emacs 0))

(provide 'agent-harbor-e2e)

;;; agent-harbor-e2e.el ends here
