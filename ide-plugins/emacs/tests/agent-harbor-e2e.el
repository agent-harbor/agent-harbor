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

(defun agent-harbor-e2e-print-json (value)
  "Print VALUE between markers consumed by the Rust harness."
  (princ "AH_JSON_BEGIN\n")
  (princ (json-encode value))
  (princ "\nAH_JSON_END\n")
  (kill-emacs 0))

(provide 'agent-harbor-e2e)

;;; agent-harbor-e2e.el ends here
