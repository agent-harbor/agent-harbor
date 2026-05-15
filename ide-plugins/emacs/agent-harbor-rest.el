;;; agent-harbor-rest.el --- Agent Harbor REST client -*- lexical-binding: t; -*-

;; Copyright 2026 Schelling Point Labs Inc
;; SPDX-License-Identifier: AGPL-3.0-only

;;; Commentary:

;; Synchronous REST boundary used by the Emacs MVP.  plz.el is preferred when
;; present; repo-local test environments without plz use curl or url.el.

;;; Code:

(require 'json)
(require 'subr-x)
(require 'url)
(require 'url-http)
(require 'agent-harbor-models)

(declare-function plz "ext:plz")

(defgroup agent-harbor-rest nil
  "Agent Harbor REST client."
  :group 'tools)

(defcustom agent-harbor-rest-base-url nil
  "Optional daemon base URL override for REST calls."
  :type '(choice (const :tag "Discover daemon" nil) string)
  :group 'agent-harbor-rest)

(defcustom agent-harbor-rest-timeout 2
  "Per-request timeout in seconds."
  :type 'number
  :group 'agent-harbor-rest)

(defcustom agent-harbor-rest-retry-delays '(0.05 0.1 0.2)
  "Retry backoff delays in seconds for boundary REST calls."
  :type '(repeat number)
  :group 'agent-harbor-rest)

(define-error 'agent-harbor-rest-error "Agent Harbor REST error")

(defun agent-harbor-rest-normalize-url (url)
  "Normalize daemon URL string URL."
  (let ((trimmed (string-trim url)))
    (when (string-empty-p trimmed)
      (signal 'agent-harbor-rest-error '("daemon URL is empty")))
    (setq trimmed
          (if (string-match-p "\\`[[:alpha:]][[:alnum:]+.-]*://" trimmed)
              trimmed
            (concat "http://" trimmed)))
    (replace-regexp-in-string "/+\\'" "" trimmed)))

(defun agent-harbor-rest-api-base-url (base-url)
  "Return the v1 API base URL for BASE-URL."
  (concat (agent-harbor-rest-normalize-url base-url) "/api/v1"))

(defun agent-harbor-rest--decode-json-string (body)
  "Decode JSON BODY into alists and lists."
  (json-parse-string body :object-type 'alist :array-type 'list :null-object nil :false-object :false))

(defun agent-harbor-rest--json-from-current-buffer ()
  "Read the HTTP response in the current url.el buffer as JSON."
  (goto-char (point-min))
  (unless (re-search-forward "\r?\n\r?\n" nil t)
    (signal 'agent-harbor-rest-error '("HTTP response did not contain headers")))
  (agent-harbor-rest--decode-json-string
   (decode-coding-string (buffer-substring-no-properties (point) (point-max)) 'utf-8)))

(defun agent-harbor-rest--curl-get-json (url)
  "Fetch URL as JSON through curl."
  (let* ((buffer (generate-new-buffer " *agent-harbor-curl*"))
         (status (unwind-protect
                     (call-process
                      "curl" nil buffer nil
                      "--noproxy" "*" "--fail" "--silent" "--show-error" "--location"
                      "--max-time" (number-to-string agent-harbor-rest-timeout)
                      "--header" "Accept: application/json"
                      url)
                   (unless (buffer-live-p buffer)
                     (setq buffer nil)))))
    (unwind-protect
        (if (and (integerp status) (zerop status))
            (with-current-buffer buffer
              (agent-harbor-rest--decode-json-string
               (decode-coding-string (buffer-string) 'utf-8)))
          (signal 'agent-harbor-rest-error
                  (list (format "curl request failed for %s: %s" url
                                (and buffer (with-current-buffer buffer (buffer-string)))))))
      (when (buffer-live-p buffer)
        (kill-buffer buffer)))))

(defun agent-harbor-rest--url-get-json (url)
  "Fetch URL as JSON through url.el."
  (let ((url-request-method "GET")
        (url-request-extra-headers '(("Accept" . "application/json")))
        (url-proxy-services nil))
    (let ((buffer (url-retrieve-synchronously url t nil agent-harbor-rest-timeout)))
      (unless buffer
        (signal 'agent-harbor-rest-error (list (format "request timed out for %s" url))))
      (unwind-protect
          (with-current-buffer buffer
            (let ((status (bound-and-true-p url-http-response-status)))
              (unless (and (integerp status) (<= 200 status 299))
                (signal 'agent-harbor-rest-error
                        (list (format "request failed for %s with HTTP %s" url status)))))
            (agent-harbor-rest--json-from-current-buffer))
        (kill-buffer buffer)))))

(defun agent-harbor-rest--plz-get-json (url)
  "Fetch URL as JSON through plz.el."
  (unless (require 'plz nil t)
    (signal 'agent-harbor-rest-error '("plz is unavailable")))
  (plz 'get url
    :as (lambda ()
          (json-parse-buffer :object-type 'alist :array-type 'list
                             :null-object nil :false-object :false))
    :headers '(("Accept" . "application/json"))
    :timeout agent-harbor-rest-timeout))

(defun agent-harbor-rest--get-json-once (url)
  "Fetch URL once using the best available backend."
  (cond
   ((require 'plz nil t) (agent-harbor-rest--plz-get-json url))
   ((executable-find "curl") (agent-harbor-rest--curl-get-json url))
   (t (agent-harbor-rest--url-get-json url))))

(defun agent-harbor-rest-get-json (url &optional retry-delays)
  "Fetch URL as JSON, retrying with RETRY-DELAYS at the boundary."
  (let ((delays (or retry-delays agent-harbor-rest-retry-delays))
        last-error)
    (catch 'done
      (while t
        (condition-case err
            (throw 'done (agent-harbor-rest--get-json-once url))
          (error (setq last-error err)))
        (if delays
            (progn
              (sleep-for (car delays))
              (setq delays (cdr delays)))
          (signal (car last-error) (cdr last-error)))))))

(defun agent-harbor-rest--base-url (base-url)
  "Resolve BASE-URL or the discovered daemon endpoint."
  (or base-url
      agent-harbor-rest-base-url
      (and (boundp 'agent-harbor-daemon-endpoint) agent-harbor-daemon-endpoint)
      (signal 'agent-harbor-rest-error '("daemon endpoint is not discovered"))))

(defun agent-harbor-rest-list-tasks (&optional base-url)
  "Return daemon tasks from BASE-URL as `agent-harbor-task' values."
  (let* ((url (concat (agent-harbor-rest-api-base-url
                       (agent-harbor-rest--base-url base-url))
                      "/tasks"))
         (json (agent-harbor-rest-get-json url))
         (tasks (or (alist-get 'tasks json) (alist-get "tasks" json nil nil #'equal))))
    (mapcar #'agent-harbor-models-task-from-json tasks)))

(defun agent-harbor-rest-list-tasks-raw (&optional base-url)
  "Return raw daemon task JSON alists from BASE-URL."
  (let* ((url (concat (agent-harbor-rest-api-base-url
                       (agent-harbor-rest--base-url base-url))
                      "/tasks"))
         (json (agent-harbor-rest-get-json url)))
    (or (alist-get 'tasks json) (alist-get "tasks" json nil nil #'equal))))

(defun agent-harbor-rest-task-sessions (task-id &optional base-url)
  "Return raw session summaries for TASK-ID from BASE-URL."
  (let* ((url (concat (agent-harbor-rest-api-base-url
                       (agent-harbor-rest--base-url base-url))
                      "/tasks/" (url-hexify-string task-id) "/sessions"))
         (json (agent-harbor-rest-get-json url)))
    (or (alist-get 'sessions json) (alist-get "sessions" json nil nil #'equal))))

(defun agent-harbor-rest-list-sessions-raw (&optional base-url)
  "Return raw daemon sessions from BASE-URL."
  (let* ((url (concat (agent-harbor-rest-api-base-url
                       (agent-harbor-rest--base-url base-url))
                      "/sessions?perPage=100"))
         (json (agent-harbor-rest-get-json url)))
    (or (alist-get 'items json) (alist-get "items" json nil nil #'equal))))

(defun agent-harbor-rest-session-history (session-id &optional base-url)
  "Return raw event history response for SESSION-ID from BASE-URL."
  (let ((url (concat (agent-harbor-rest-api-base-url
                      (agent-harbor-rest--base-url base-url))
                     "/sessions/" (url-hexify-string session-id)
                     "/events/history?limit=200")))
    (agent-harbor-rest-get-json url)))

(defun agent-harbor-rest-task-diff (task-id &optional base-url)
  "Return raw task diff response for TASK-ID from BASE-URL."
  (let ((url (concat (agent-harbor-rest-api-base-url
                      (agent-harbor-rest--base-url base-url))
                     "/tasks/" (url-hexify-string task-id) "/diff")))
    (agent-harbor-rest-get-json url)))

(provide 'agent-harbor-rest)

;;; agent-harbor-rest.el ends here
