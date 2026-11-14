;;; agent-harbor-sidebar-resume-test.el --- Stopped/interrupted sessions -*- lexical-binding: t; -*-

;; Copyright 2026 Schelling Point Labs Inc
;; SPDX-License-Identifier: AGPL-3.0-only

;;; Commentary:

;; A `stopped' or `interrupted' session is dormant, not failed, and can be
;; resumed (operator decision 2026-11-12, specs/Session-Activity-States.md
;; § How an execution ends, decision 5).  These tests pin how the sidebar shows
;; such a task and the resume command it offers for one.

;;; Code:

(require 'cl-lib)
(require 'ert)
(require 'agent-harbor-sidebar)

(defun agent-harbor-sidebar-resume-test--log (name &optional detail)
  "Write a unique log file for test NAME, with optional DETAIL."
  (let* ((root (or (getenv "TMPDIR") temporary-file-directory))
         (dir (expand-file-name "agent-harbor-ert" root))
         (file (expand-file-name (format "%s-%s.log" name (float-time)) dir)))
    (make-directory dir t)
    (write-region (format "test=%s\n%S\n" name detail) nil file nil 'silent)
    file))

(defmacro agent-harbor-sidebar-resume-test--with-task (sessions &rest body)
  "Run BODY with one task `task-1' whose sessions are SESSIONS."
  (declare (indent 1))
  `(let ((agent-harbor-sidebar--tasks '(((id . "task-1") (status . "pending"))))
         (agent-harbor-sidebar--task-sessions (make-hash-table :test #'equal))
         (agent-harbor-sidebar--session-events (make-hash-table :test #'equal))
         (agent-harbor-sidebar--task-feedback (make-hash-table :test #'equal))
         (agent-harbor-sidebar--full-sessions (make-hash-table :test #'equal))
         (agent-harbor-sidebar--selected-task-id "task-1")
         (agent-harbor-rest-base-url "http://127.0.0.1:9"))
     (puthash "task-1" ,sessions agent-harbor-sidebar--task-sessions)
     ,@body))

(defun agent-harbor-sidebar-resume-test--row-face (sessions)
  "Return (TEXT . FACE) of the status word in the row of a task with SESSIONS."
  (agent-harbor-sidebar-resume-test--with-task sessions
    (with-temp-buffer
      (agent-harbor-sidebar--insert-task-row (car agent-harbor-sidebar--tasks) nil)
      (goto-char (point-min))
      (forward-char 2)
      (cons (buffer-substring-no-properties (point-min) (line-end-position))
            (get-text-property (point) 'face)))))

(ert-deftest agent-harbor-sidebar-stopped-is-its-own-state-not-failed ()
  (agent-harbor-sidebar-resume-test--with-task '(((id . "s-1") (status . "stopped")))
    (let ((status (agent-harbor-sidebar--task-status (car agent-harbor-sidebar--tasks)))
          (row (agent-harbor-sidebar-resume-test--row-face
                '(((id . "s-1") (status . "stopped"))))))
      (agent-harbor-sidebar-resume-test--log "stopped" (list status row))
      (should (equal status "stopped"))
      (should-not (agent-harbor-sidebar--failure-status-p "stopped"))
      (should (string-prefix-p "  stopped" (car row)))
      (should (string-match-p "resumable" (car row)))
      (should (eq (cdr row) 'agent-harbor-status-stopped))
      (should-not (eq (agent-harbor-sidebar--status-face "stopped")
                      (agent-harbor-sidebar--status-face "failed"))))))

(ert-deftest agent-harbor-sidebar-interrupted-is-its-own-state-not-failed ()
  (agent-harbor-sidebar-resume-test--with-task '(((id . "s-1") (status . "interrupted")))
    (let ((status (agent-harbor-sidebar--task-status (car agent-harbor-sidebar--tasks)))
          (row (agent-harbor-sidebar-resume-test--row-face
                '(((id . "s-1") (status . "interrupted"))))))
      (agent-harbor-sidebar-resume-test--log "interrupted" (list status row))
      (should (equal status "interrupted"))
      (should-not (agent-harbor-sidebar--failure-status-p "interrupted"))
      (should (string-prefix-p "  interrupted" (car row)))
      (should (eq (cdr row) 'agent-harbor-status-interrupted))
      (should (eq (agent-harbor-sidebar--status-face "failed") 'agent-harbor-status-failed)))))

(ert-deftest agent-harbor-sidebar-resumable-is-exactly-stopped-and-interrupted ()
  (let ((result (mapcar (lambda (status)
                          (cons status (and (agent-harbor-sidebar--session-resumable-p
                                             `((id . "s") (status . ,status)))
                                            t)))
                        '("stopped" "interrupted" "failed" "cancelled" "completed" "running"))))
    (agent-harbor-sidebar-resume-test--log "resumable" result)
    (should (equal result '(("stopped" . t) ("interrupted" . t) ("failed")
                            ("cancelled") ("completed") ("running"))))))

(ert-deftest agent-harbor-sidebar-explicit-resumable-false-is-honoured ()
  (let ((flagged '((id . "s-1") (status . "stopped") (resumable . :false))))
    (should-not (agent-harbor-sidebar--session-resumable-p flagged))
    (should (agent-harbor-sidebar--session-resumable-p
             '((id . "s-2") (status . "failed") (resumable . t))))
    (let ((row (agent-harbor-sidebar-resume-test--row-face (list flagged))))
      (agent-harbor-sidebar-resume-test--log "explicit-false" row)
      (should (string-prefix-p "  stopped" (car row)))
      (should-not (string-match-p "resumable" (car row))))))

(ert-deftest agent-harbor-sidebar-resume-posts-for-a-resumable-session ()
  (let (requests)
    (agent-harbor-sidebar-resume-test--with-task
        '(((id . "s-1") (status . "completed")) ((id . "s-2") (status . "interrupted")))
      (cl-letf (((symbol-function 'agent-harbor-rest-bytes-request)
                 (lambda (method url &rest _)
                   (push (list method url) requests)
                   ""))
                ((symbol-function 'agent-harbor-sidebar-refresh) #'ignore))
        (agent-harbor-sidebar-resume-session "task-1")))
    (agent-harbor-sidebar-resume-test--log "resume-posts" requests)
    (should (equal requests
                   '(("POST" "http://127.0.0.1:9/api/v1/sessions/s-2/resume"))))))

(ert-deftest agent-harbor-sidebar-resume-refuses-a-non-resumable-session ()
  (let (requests)
    (dolist (sessions '((((id . "s-1") (status . "failed")))
                        (((id . "s-1") (status . "cancelled")))
                        (((id . "s-1") (status . "completed")))
                        (((id . "s-1") (status . "running")))
                        (((id . "s-1") (status . "stopped") (resumable . :false)))))
      (agent-harbor-sidebar-resume-test--with-task sessions
        (cl-letf (((symbol-function 'agent-harbor-rest-bytes-request)
                   (lambda (method url &rest _)
                     (push (list method url) requests)
                     ""))
                  ((symbol-function 'agent-harbor-sidebar-refresh) #'ignore))
          (let ((err (should-error (agent-harbor-sidebar-resume-session "task-1")
                                   :type 'user-error)))
            (should (string-match-p "not resumable" (error-message-string err)))))))
    (agent-harbor-sidebar-resume-test--log "resume-refuses" requests)
    (should-not requests)))

(ert-deftest agent-harbor-sidebar-resume-is-bound-in-the-sidebar ()
  (should (eq (lookup-key agent-harbor-sidebar-mode-map (kbd "R"))
              #'agent-harbor-sidebar-resume-session)))

(provide 'agent-harbor-sidebar-resume-test)

;;; agent-harbor-sidebar-resume-test.el ends here
