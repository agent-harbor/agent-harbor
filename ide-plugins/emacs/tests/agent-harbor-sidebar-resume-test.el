;;; agent-harbor-sidebar-resume-test.el --- Stopped/interrupted sessions -*- lexical-binding: t; -*-

;; Copyright 2026 Schelling Point Labs Inc
;; SPDX-License-Identifier: AGPL-3.0-only

;;; Commentary:

;; A `stopped' or `interrupted' session is dormant, not failed, and can be
;; resumed (operator decision 2026-11-12, specs/Session-Activity-States.md
;; § How an execution ends, decision 5).  These tests pin how the sidebar shows
;; such a task and the resume command it offers for one.

;;; Code:

;; Refuse to run outside tests/run-isolated.sh, before any plugin code loads:
;; HOME must be inside the runner's isolated root, AH_IDE_TEST_ISOLATED, so
;; nothing a test or a library it loads writes under ~ reaches the real home.
(let ((root (getenv "AH_IDE_TEST_ISOLATED")))
  (unless (and root (> (length root) 0)
               (string-prefix-p (file-name-as-directory root)
                                (file-name-as-directory (expand-file-name "~"))))
    (error "Refusing to run: HOME=%s is not inside an isolated test root; run ide-plugins/emacs/tests/run-isolated.sh"
           (expand-file-name "~"))))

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

(defmacro agent-harbor-sidebar-resume-test--with-stubbed-rest (outcome &rest body)
  "Run BODY with the asynchronous resume request stubbed.
The stub records each session id in `requests' and its callback in
`callbacks', and calls the callback at once with OUTCOME unless OUTCOME
is nil (the request is then left in flight).  Binds `messages' and
`refreshes' too."
  (declare (indent 1))
  `(let (requests callbacks messages (refreshes 0))
     (cl-letf (((symbol-function 'agent-harbor-rest-resume-session-async)
                (lambda (session-id callback &rest _)
                  (push session-id requests)
                  (push callback callbacks)
                  (when ,outcome
                    (funcall callback ,outcome))))
               ((symbol-function 'agent-harbor-sidebar-refresh)
                (lambda () (setq refreshes (1+ refreshes))))
               ((symbol-function 'agent-harbor-sidebar-render) #'ignore)
               ((symbol-function 'message)
                (lambda (format-string &rest args)
                  (push (apply #'format format-string args) messages))))
       ,@body)))

(defun agent-harbor-sidebar-resume-test--said (messages regexp)
  "Return non-nil when one of MESSAGES matches REGEXP."
  (cl-some (lambda (text) (string-match-p regexp text)) messages))

(ert-deftest agent-harbor-sidebar-resume-posts-for-a-resumable-session ()
  (agent-harbor-sidebar-resume-test--with-task
      '(((id . "s-1") (status . "completed")) ((id . "s-2") (status . "interrupted")))
    (agent-harbor-sidebar-resume-test--with-stubbed-rest 'ok
      (agent-harbor-sidebar-resume-session "task-1")
      (agent-harbor-sidebar-resume-test--log "resume-posts" (list requests messages))
      (should (equal requests '("s-2")))
      (should (agent-harbor-sidebar-resume-test--said messages "resumed session s-2"))
      (should (= refreshes 1)))))

(ert-deftest agent-harbor-sidebar-resume-request-is-one-post-to-the-resume-route ()
  ;; The REST layer: one url.el request, POST, to the session's resume route.
  (let (calls outcomes)
    (cl-letf (((symbol-function 'url-retrieve)
               (lambda (url callback &rest _)
                 (push (list url url-request-method callback) calls)
                 (generate-new-buffer " *resume-stub*"))))
      (let ((agent-harbor-rest-base-url "http://127.0.0.1:9"))
        (agent-harbor-rest-resume-session-async
         "s 1" (lambda (outcome) (push outcome outcomes)))))
    (agent-harbor-sidebar-resume-test--log "rest-post" calls)
    (should (equal (mapcar (lambda (call) (list (car call) (cadr call))) calls)
                   '(("http://127.0.0.1:9/api/v1/sessions/s%201/resume" "POST"))))
    (should-not outcomes)
    (with-temp-buffer
      (funcall (nth 2 (car calls)) nil))
    (should (equal outcomes '(ok)))))

(ert-deftest agent-harbor-sidebar-resume-does-not-block-and-refuses-a-second ()
  (agent-harbor-sidebar-resume-test--with-task '(((id . "s-1") (status . "stopped")))
    (agent-harbor-sidebar-resume-test--with-stubbed-rest nil
      ;; The command returns with the request still in flight.
      (should (equal (agent-harbor-sidebar-resume-session "task-1") "s-1"))
      (should (agent-harbor-sidebar-resume-test--said messages "resuming s-1…"))
      (should (string-match-p "(resuming s-1…)"
                              (agent-harbor-sidebar--task-status-text
                               (car agent-harbor-sidebar--tasks))))
      (should (= refreshes 0))
      (let ((err (should-error (agent-harbor-sidebar-resume-session "task-1")
                               :type 'user-error)))
        (should (string-match-p "already resuming" (error-message-string err))))
      (should (equal requests '("s-1")))
      ;; Its completion drives the message and the refresh.
      (funcall (car callbacks) 'ok)
      (agent-harbor-sidebar-resume-test--log "async" (list requests messages refreshes))
      (should (agent-harbor-sidebar-resume-test--said messages "resumed session s-1"))
      (should (= refreshes 1))
      (should-not (gethash "task-1" agent-harbor-sidebar--resuming)))))

(ert-deftest agent-harbor-sidebar-resume-refuses-a-non-resumable-session ()
  (dolist (sessions '((((id . "s-1") (status . "failed")))
                      (((id . "s-1") (status . "cancelled")))
                      (((id . "s-1") (status . "completed")))
                      (((id . "s-1") (status . "running")))
                      (((id . "s-1") (status . "stopped") (resumable . :false)))))
    (agent-harbor-sidebar-resume-test--with-task sessions
      (agent-harbor-sidebar-resume-test--with-stubbed-rest 'ok
        (let ((err (should-error (agent-harbor-sidebar-resume-session "task-1")
                                 :type 'user-error)))
          (should (string-match-p "not resumable" (error-message-string err))))
        (agent-harbor-sidebar-resume-test--log "resume-refuses" requests)
        (should-not requests)))))

(ert-deftest agent-harbor-sidebar-resume-picks-the-newest-session-whatever-the-order ()
  ;; Newest first in the list: taking the LAST one as the newest resumes the
  ;; old execution.
  (agent-harbor-sidebar-resume-test--with-task
      '(((id . "s-new") (status . "stopped") (started_at . "2026-11-14T12:00:00Z"))
        ((id . "s-old") (status . "interrupted") (started_at . "2026-11-14T09:00:00Z")))
    (agent-harbor-sidebar-resume-test--with-stubbed-rest 'ok
      (agent-harbor-sidebar-resume-session "task-1")
      (agent-harbor-sidebar-resume-test--log "newest" requests)
      (should (equal requests '("s-new")))
      (should (equal (agent-harbor-sidebar--task-status (car agent-harbor-sidebar--tasks))
                     "stopped")))))

(ert-deftest agent-harbor-sidebar-resume-refuses-beside-a-live-sibling ()
  (dolist (live '("resuming" "provisioning" "stopping" "pausing"))
    (agent-harbor-sidebar-resume-test--with-task
        `(((id . "s-stopped") (status . "stopped") (started_at . "2026-11-14T09:00:00Z"))
          ((id . "s-live") (status . ,live) (started_at . "2026-11-14T10:00:00Z")))
      (agent-harbor-sidebar-resume-test--with-stubbed-rest 'ok
        (should-error (agent-harbor-sidebar-resume-session "task-1") :type 'user-error)
        (agent-harbor-sidebar-resume-test--log (concat "live-" live) requests)
        (should-not requests)))))

(ert-deftest agent-harbor-sidebar-failed-and-stopped-shows-stopped-resumable ()
  ;; The failed session is the newer one and listed first.
  (let ((sessions '(((id . "s-failed") (status . "failed") (started_at . "2026-11-14T10:05:00Z"))
                    ((id . "s-stopped") (status . "stopped") (started_at . "2026-11-14T10:00:00Z")))))
    (agent-harbor-sidebar-resume-test--with-task sessions
      (let ((status (agent-harbor-sidebar--task-status (car agent-harbor-sidebar--tasks)))
            (row (agent-harbor-sidebar-resume-test--row-face sessions)))
        (agent-harbor-sidebar-resume-test--log "failed-and-stopped" (list status row))
        (should (equal status "stopped"))
        (should (string-prefix-p "  stopped (resumable)" (car row)))
        (should (eq (cdr row) 'agent-harbor-status-stopped))))))

(ert-deftest agent-harbor-sidebar-resume-timeout-says-it-stopped-waiting ()
  ;; The REST layer against a real local server that accepts the connection
  ;; and never answers.  Deleting the request's network process runs url.el's
  ;; sentinel, which calls the request's callback with no error: the outcome
  ;; must still be `timeout', exactly once.
  (let* ((connections nil)
         (server (make-network-process
                  :name "ah-hanging-daemon" :server t :host 'local :service t
                  :family 'ipv4 :noquery t
                  :log (lambda (_server connection _message)
                         (push connection connections))))
         (port (process-contact server :service))
         outcomes)
    (unwind-protect
        (let ((agent-harbor-rest-base-url (format "http://127.0.0.1:%d" port))
              (agent-harbor-rest-resume-timeout 1))
          (agent-harbor-rest-resume-session-async
           "s-1" (lambda (outcome) (push outcome outcomes)))
          (should-not outcomes)
          (let ((deadline (+ (float-time) 10)))
            (while (and (null outcomes) (< (float-time) deadline))
              (accept-process-output nil 0.05)))
          ;; Anything the sentinel delivers late must not add a second outcome.
          (accept-process-output nil 0.2))
      (dolist (connection connections)
        (when (process-live-p connection)
          (delete-process connection)))
      (delete-process server))
    (agent-harbor-sidebar-resume-test--log "rest-timeout" (list outcomes connections))
    (should connections)
    (should (equal outcomes '(timeout))))
  ;; The command's report of it: no promise that the resume will happen.
  (agent-harbor-sidebar-resume-test--with-task '(((id . "s-1") (status . "stopped")))
    (agent-harbor-sidebar-resume-test--with-stubbed-rest 'timeout
      (should (equal (agent-harbor-sidebar-resume-session "task-1") "s-1"))
      (agent-harbor-sidebar-resume-test--log "timeout" (list messages refreshes))
      (should (agent-harbor-sidebar-resume-test--said
               messages "stopped waiting for the resume of session s-1 after 90s; the server may not have finished it; refresh to see its state"))
      (should-not (agent-harbor-sidebar-resume-test--said messages "requested"))
      (should (= refreshes 1)))))

(ert-deftest agent-harbor-sidebar-resume-failure-is-a-message ()
  ;; An HTTP error whose text says "timed out" is a failure, not a timeout:
  ;; the timeout is the REST layer's timer, not a substring.
  (let (outcomes)
    (cl-letf (((symbol-function 'url-retrieve)
               (lambda (_url callback &rest _)
                 (with-temp-buffer
                   (funcall callback '(:error (error http 500 "upstream timed out"))))
                 (generate-new-buffer " *resume-stub*"))))
      (let ((agent-harbor-rest-base-url "http://127.0.0.1:9"))
        (agent-harbor-rest-resume-session-async
         "s-1" (lambda (outcome) (push outcome outcomes)))))
    (agent-harbor-sidebar-resume-test--log "rest-failure" outcomes)
    (should (eq (car-safe (car outcomes)) 'error))
    (should (string-match-p "500" (cadr (car outcomes)))))
  (agent-harbor-sidebar-resume-test--with-task '(((id . "s-1") (status . "stopped")))
    (agent-harbor-sidebar-resume-test--with-stubbed-rest '(error "http 500 upstream timed out")
      (agent-harbor-sidebar-resume-session "task-1")
      (agent-harbor-sidebar-resume-test--log "failure" (list messages refreshes))
      (should (agent-harbor-sidebar-resume-test--said messages "could not resume session s-1"))
      (should-not (agent-harbor-sidebar-resume-test--said messages "stopped waiting"))
      (should (= refreshes 1)))))

(ert-deftest agent-harbor-sidebar-resume-with-no-endpoint-leaves-no-resume-in-flight ()
  (let ((agent-harbor-daemon-endpoint nil) requests messages)
    (agent-harbor-sidebar-resume-test--with-task '(((id . "s-1") (status . "stopped")))
      (cl-letf (((symbol-function 'url-retrieve)
                 (lambda (url &rest _)
                   (push url requests)
                   (generate-new-buffer " *resume-stub*")))
                ((symbol-function 'agent-harbor-sidebar-refresh) #'ignore)
                ((symbol-function 'agent-harbor-sidebar-render) #'ignore)
                ((symbol-function 'message)
                 (lambda (format-string &rest args)
                   (push (apply #'format format-string args) messages))))
        ;; The daemon endpoint is not known: a message, and no resume left in
        ;; flight.
        (let ((agent-harbor-rest-base-url nil))
          (let ((err (should-error (agent-harbor-sidebar-resume-session "task-1")
                                   :type 'user-error)))
            (should (string-match-p "cannot resume task task-1" (error-message-string err))))
          (should-not (gethash "task-1" agent-harbor-sidebar--resuming)))
        ;; Once it is known, the next resume goes through.
        (should (equal (agent-harbor-sidebar-resume-session "task-1") "s-1"))
        (agent-harbor-sidebar-resume-test--log "no-endpoint" (list requests messages))
        (should (equal requests '("http://127.0.0.1:9/api/v1/sessions/s-1/resume")))
        (clrhash agent-harbor-sidebar--resuming)))))

(ert-deftest agent-harbor-sidebar-action-line-end-still-shares ()
  (with-temp-buffer
    (let ((inhibit-read-only t))
      (agent-harbor-sidebar--insert-focused-action-row "task-1" t))
    (goto-char (point-min))
    (end-of-line)
    (should (eq (get-text-property (point) 'agent-harbor-action) 'share-task))
    (should (equal (get-text-property (point) 'agent-harbor-task-id) "task-1"))
    (goto-char (point-min))
    (search-forward "[Resume")
    (should (eq (get-text-property (point) 'agent-harbor-action) 'resume-session))))

(ert-deftest agent-harbor-sidebar-resume-is-bound-in-the-sidebar ()
  (should (eq (lookup-key agent-harbor-sidebar-mode-map (kbd "R"))
              #'agent-harbor-sidebar-resume-session)))

(provide 'agent-harbor-sidebar-resume-test)

;;; agent-harbor-sidebar-resume-test.el ends here
