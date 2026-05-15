;;; agent-harbor-uri.el --- Agent Harbor URI dispatch -*- lexical-binding: t; -*-

;; Copyright 2026 Schelling Point Labs Inc
;; SPDX-License-Identifier: AGPL-3.0-only

;;; Commentary:

;; Local-only handling for M24 `agent-harbor://task/...` and
;; `agent-harbor://fs/...` routes.  Cross-machine `host` and `token` URLs are
;; intentionally rejected until the later rendezvous milestones are implemented.

;;; Code:

(require 'cl-lib)
(require 'subr-x)
(require 'url-parse)
(require 'url-util)
(require 'agent-harbor-daemon)
(require 'agent-harbor-models)
(require 'agent-harbor-rest)
(require 'agent-harbor-sidebar)
(require 'agent-harbor-workspace)

(declare-function org-link-set-parameters "ol" (type &rest parameters))

(defvar agent-harbor-uri-last-result nil
  "Last successful Agent Harbor URI dispatch result.")

(defvar agent-harbor-uri-last-error nil
  "Last Agent Harbor URI dispatch error message.")

(defun agent-harbor-uri--segment (value label)
  "Validate VALUE as a single path segment named LABEL."
  (unless (and (stringp value) (not (string-empty-p (string-trim value))))
    (user-error "agent-harbor URI is missing %s" label))
  (when (string-match-p "[/\\]" value)
    (user-error "agent-harbor URI %s must be a single path segment" label))
  value)

(defun agent-harbor-uri--query-pairs (query)
  "Return parsed QUERY pairs."
  (and query (url-parse-query-string query)))

(defun agent-harbor-uri--reject-cross-machine (query)
  "Reject cross-machine QUERY parameters."
  (dolist (pair (agent-harbor-uri--query-pairs query))
    (when (member (car pair) '("host" "token"))
      (user-error "cross-machine agent-harbor host/token URLs are not supported locally"))))

(defun agent-harbor-uri-parse (uri)
  "Parse and validate URI into a route alist."
  (let* ((parsed (url-generic-parse-url uri))
         (scheme (url-type parsed)))
    (unless (equal scheme "agent-harbor")
      (user-error "unsupported URI scheme: %s" (or scheme "")))
    (when (or (url-user parsed) (url-password parsed))
      (user-error "agent-harbor URI credentials are not supported"))
    (let* ((filename (or (url-filename parsed) ""))
           (path-query (split-string filename "\\?" t))
           (raw-path (car path-query))
           (query (cadr path-query)))
      (agent-harbor-uri--reject-cross-machine query)
      (let* ((parts (mapcar #'url-unhex-string
                             (delq nil
                                   (append (list (url-host parsed))
                                           (split-string (or raw-path "") "/" t))))))
        (pcase parts
          (`("task" ,task-id)
           `((kind . task) (taskId . ,(agent-harbor-uri--segment task-id "task id"))))
          (`("fs" "branch" ,branch-id)
           `((kind . fs-branch) (branchId . ,(agent-harbor-uri--segment branch-id "branch id"))))
          (`("fs" "snapshot" ,snapshot-id)
           `((kind . fs-snapshot)
             (snapshotId . ,(agent-harbor-uri--segment snapshot-id "snapshot id"))))
          (_ (user-error "unsupported agent-harbor URI path: %s" (string-join parts "/"))))))))

(defun agent-harbor-uri--get (key alist)
  "Return KEY from ALIST."
  (agent-harbor-models--alist-get key alist))

(defun agent-harbor-uri--branch-session-id (branch)
  "Return session id for BRANCH."
  (or (agent-harbor-uri--get "sessionId" branch)
      (agent-harbor-uri--get "session_id" branch)))

(defun agent-harbor-uri--branch-root (branch)
  "Return local workspace path for BRANCH."
  (or (agent-harbor-uri--get "workspacePath" branch)
      (agent-harbor-uri--get "workspace_path" branch)))

(defun agent-harbor-uri--snapshot-root (snapshot)
  "Return local workspace path for SNAPSHOT."
  (or (agent-harbor-uri--get "workspacePath" snapshot)
      (agent-harbor-uri--get "workspace_path" snapshot)))

(defun agent-harbor-uri--ensure-daemon ()
  "Ensure daemon discovery has populated a REST endpoint."
  (unless (and agent-harbor-daemon-endpoint
               (eq agent-harbor-daemon-state 'connected))
    (agent-harbor-daemon-refresh))
  (unless agent-harbor-daemon-endpoint
    (user-error "Agent Harbor daemon is not connected: %s"
                (or agent-harbor-daemon-last-error "unknown error"))))

(defun agent-harbor-uri--branch-updated-at (branch)
  "Return updated timestamp for BRANCH."
  (or (agent-harbor-uri--get "updatedAt" branch)
      (agent-harbor-uri--get "updated_at" branch)
      ""))

(defun agent-harbor-uri--session-id (session)
  "Return id for SESSION."
  (agent-harbor-uri--get "id" session))

(defun agent-harbor-uri--session-branch-id (session)
  "Return branch id for SESSION."
  (or (agent-harbor-uri--get "agentfsBranchId" session)
      (agent-harbor-uri--get "agentfs_branch_id" session)))

(defun agent-harbor-uri--branches-for-sessions (session-ids)
  "Return branches associated with SESSION-IDS."
  (cl-loop for session-id in session-ids
           append (agent-harbor-rest-list-branches-raw session-id)))

(defun agent-harbor-uri--newest-branch (branches)
  "Return newest branch from BRANCHES."
  (car
   (sort (copy-sequence branches)
         (lambda (left right)
           (string< (agent-harbor-uri--branch-updated-at right)
                    (agent-harbor-uri--branch-updated-at left))))))

(defun agent-harbor-uri--task-branch (task-id)
  "Return (BRANCH . SESSION-ID) for TASK-ID."
  (let* ((sessions (agent-harbor-rest-task-sessions task-id))
         (session-ids (delq nil (mapcar #'agent-harbor-uri--session-id sessions)))
         (branches (agent-harbor-uri--branches-for-sessions session-ids)))
    (or
     (catch 'found
       (dolist (session sessions)
         (when-let ((branch-id (agent-harbor-uri--session-branch-id session)))
           (when-let ((branch (cl-find branch-id branches
                                       :key (lambda (candidate)
                                              (agent-harbor-uri--get "id" candidate))
                                       :test #'equal)))
             (throw 'found (cons branch (agent-harbor-uri--session-id session)))))))
     (when-let ((branch (agent-harbor-uri--newest-branch branches)))
       (cons branch (agent-harbor-uri--branch-session-id branch))))))

(defun agent-harbor-uri--open-directory (root)
  "Open ROOT with the local editor's normal directory surface."
  (unless (and root (file-directory-p root))
    (user-error "Agent Harbor local path is not a directory: %s" root))
  (dired root)
  root)

(defun agent-harbor-uri--open-route (route)
  "Open validated ROUTE."
  (agent-harbor-uri--ensure-daemon)
  (pcase (agent-harbor-uri--get "kind" route)
    ('task
     (let* ((task-id (agent-harbor-uri--get "taskId" route))
            (target (agent-harbor-uri--task-branch task-id))
            (branch (car-safe target))
            (session-id (cdr-safe target))
            (branch-id (and branch (agent-harbor-uri--get "id" branch)))
            (root (and branch (agent-harbor-uri--branch-root branch))))
       (unless (and branch-id root)
         (user-error "task %s does not have a local AgentFS branch path" task-id))
       (agent-harbor-sidebar-open)
       (agent-harbor-sidebar-focus-task task-id)
       (agent-harbor-workspace-reroot task-id (mapcar #'agent-harbor-uri--session-id
                                                      (agent-harbor-rest-task-sessions task-id))
                                      branch-id)
       `((kind . task) (taskId . ,task-id) (sessionId . ,session-id)
         (branchId . ,branch-id) (root . ,root))))
    ('fs-branch
     (let* ((branch-id (agent-harbor-uri--get "branchId" route))
            (branch (agent-harbor-rest-get-branch-raw branch-id))
            (root (agent-harbor-uri--branch-root branch)))
       (agent-harbor-uri--open-directory root)
       `((kind . fs-branch) (branchId . ,(agent-harbor-uri--get "id" branch))
         (root . ,root))))
    ('fs-snapshot
     (let* ((snapshot-id (agent-harbor-uri--get "snapshotId" route))
            (snapshot (agent-harbor-rest-get-snapshot-raw snapshot-id))
            (root (agent-harbor-uri--snapshot-root snapshot)))
       (agent-harbor-uri--open-directory root)
       `((kind . fs-snapshot) (snapshotId . ,(agent-harbor-uri--get "id" snapshot))
         (root . ,root))))
    (_ (user-error "unsupported Agent Harbor URI route: %S" route))))

;;;###autoload
(defun agent-harbor-uri-open (uri)
  "Open local Agent Harbor URI."
  (interactive "sAgent Harbor URI: ")
  (condition-case err
      (setq agent-harbor-uri-last-result
            (agent-harbor-uri--open-route (agent-harbor-uri-parse uri))
            agent-harbor-uri-last-error nil)
    (error
     (setq agent-harbor-uri-last-error (error-message-string err))
     (signal (car err) (cdr err)))))

;;;###autoload
(defun agent-harbor-dispatch-url (uri)
  "Dispatch URI for `emacsclient -e' callers."
  (agent-harbor-uri-open uri))

(defun agent-harbor-uri-open-org-link (path _)
  "Open Org ah: PATH."
  (agent-harbor-uri-open (concat "agent-harbor://" path)))

(when (and (require 'ol nil t)
           (fboundp 'org-link-set-parameters))
  (org-link-set-parameters "ah" :follow #'agent-harbor-uri-open-org-link))

(provide 'agent-harbor-uri)

;;; agent-harbor-uri.el ends here
