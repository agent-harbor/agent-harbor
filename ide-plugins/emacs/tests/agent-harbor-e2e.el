;;; agent-harbor-e2e.el --- Batch helpers for Agent Harbor E2E tests -*- lexical-binding: t; -*-

;; Copyright 2026 Schelling Point Labs Inc
;; SPDX-License-Identifier: AGPL-3.0-only

;;; Code:

(require 'cl-lib)
(require 'json)
(require 'agent-harbor)

(defun agent-harbor-e2e--configure ()
  "Configure short polling for batch E2E tests."
  (setq agent-harbor-daemon-poll-interval 0.1)
  (setq agent-harbor-daemon-probe-timeout 1.0)
  (setq agent-harbor-sidebar-refresh-interval 0.2))

(defun agent-harbor-e2e--open-without-timers ()
  "Open the sidebar while keeping refresh under test control."
  (cl-letf (((symbol-function 'agent-harbor-sidebar-start-refresh) (lambda () nil))
            ((symbol-function 'agent-harbor-daemon-start-monitor) (lambda () nil)))
    (agent-harbor)))

(defun agent-harbor-e2e-wait-single (task-id expected-file timeout)
  "Return sidebar state after TASK-ID reaches completed with EXPECTED-FILE."
  (agent-harbor-e2e--configure)
  (let ((state nil))
    (unwind-protect
        (progn
          (agent-harbor-e2e--open-without-timers)
          (let ((deadline (+ (float-time) timeout)))
            (while (< (float-time) deadline)
              (accept-process-output nil 0.1)
              (sleep-for 0.1)
              (agent-harbor-sidebar-refresh)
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

(defun agent-harbor-e2e-create-task-from-entry
    (prompt title workspace branch model acp-binary acp-args llm-base-url timeout)
  "Create a task through the Emacs task-entry buffer and return sidebar state."
  (agent-harbor-e2e--configure)
  (let ((payload nil))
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
                                    (> (or (alist-get 'timelineEventCount candidate) 0) 0)
                                    (not (null (alist-get 'selectedBranchId candidate))))))))
                (setq payload `((created . ,created)
                                (state . ,state)))))))
      (agent-harbor-sidebar-stop-refresh)
      (agent-harbor-daemon-stop-monitor))
    payload))

(defun agent-harbor-e2e-wait-task-text (task-id text-snippet timeout)
  "Wait until TASK-ID is selected and its timeline contains TEXT-SNIPPET."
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
                   (and (equal (alist-get 'selectedTaskId candidate) task-id)
                        (alist-get 'selectedSessionId candidate)
                        (agent-harbor-e2e--state-has-timeline-text-p
                         candidate text-snippet)))))
          state)
      (agent-harbor-sidebar-stop-refresh)
      (agent-harbor-daemon-stop-monitor))))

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

(defun agent-harbor-e2e-print-json (value)
  "Print VALUE between markers consumed by the Rust harness."
  (princ "AH_JSON_BEGIN\n")
  (princ (json-encode value))
  (princ "\nAH_JSON_END\n")
  (kill-emacs 0))

(provide 'agent-harbor-e2e)

;;; agent-harbor-e2e.el ends here
