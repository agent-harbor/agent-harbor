;;; agent-harbor-workspace-test.el --- Tests for workspace re-rooting -*- lexical-binding: t; -*-

;; Copyright 2026 Schelling Point Labs Inc
;; SPDX-License-Identifier: AGPL-3.0-only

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
(require 'subr-x)
(require 'agent-harbor-workspace)

(defun agent-harbor-workspace-test--log (name)
  "Create a unique log file for test NAME."
  (let* ((root (or (getenv "TMPDIR") temporary-file-directory))
         (path (expand-file-name
                (format "agent-harbor-workspace-%s-%s.log" name (float-time))
                root)))
    (write-region (format "test=%s\n" name) nil path nil 'silent)
    path))

(defmacro agent-harbor-workspace-test--with-temp-branches (name &rest body)
  "Run BODY with temporary branch roots for NAME."
  (declare (indent 1))
  `(let* ((_log (agent-harbor-workspace-test--log ,name))
          (root (make-temp-file "ah-workspace-ert-" t))
          (branch-a (expand-file-name "branch-a" root))
          (branch-b (expand-file-name "branch-b" root)))
     (make-directory (expand-file-name "src" branch-a) t)
     (make-directory (expand-file-name "src" branch-b) t)
     (unwind-protect
         (let ((agent-harbor-workspace--current-task-id nil)
               (agent-harbor-workspace--current-branch-id nil)
               (agent-harbor-workspace--current-root nil)
               (agent-harbor-workspace--stashed-paths (make-hash-table :test #'equal))
               (agent-harbor-workspace--managed-watch-descriptors nil)
               (agent-harbor-after-reroot-hook nil))
           ,@body)
       (dolist (buffer (buffer-list))
         (when (and (buffer-file-name buffer)
                    (string-prefix-p root (buffer-file-name buffer)))
           (kill-buffer buffer)))
       (delete-directory root t))))

(ert-deftest agent-harbor-workspace-clean-buffer-follows-manifest ()
  (agent-harbor-workspace-test--with-temp-branches "clean-buffer"
    (write-region "export const color = \"blue\";\n" nil
                  (expand-file-name "src/theme.ts" branch-a))
    (write-region "export const color = \"green\";\n" nil
                  (expand-file-name "src/theme.ts" branch-b))
    (let* ((manifest '((from_branch . "branch-a")
                       (to_branch . "branch-b")
                       (changes . [((path . "src/theme.ts")
                                    (kind . "modified"))])))
           (hook-calls nil))
      (cl-letf (((symbol-function 'agent-harbor-rest-list-branches-raw)
                 (lambda (session-id &optional _base-url)
                   (when (equal session-id "session-b")
                     `(((id . "branch-b")
                        (sessionId . "session-b")
                        (workspacePath . ,branch-b)
                        (updatedAt . "2026-05-15T00:00:00Z"))))))
                ((symbol-function 'agent-harbor-rest-sandbox-diff)
                 (lambda (_task-id from to &optional _base-url)
                   (should (equal from "branch-a"))
                   (should (equal to "branch-b"))
                   manifest)))
        (setq agent-harbor-workspace--current-task-id "task-a"
              agent-harbor-workspace--current-branch-id "branch-a"
              agent-harbor-workspace--current-root
              (file-name-as-directory branch-a))
        (add-hook 'agent-harbor-after-reroot-hook
                  (lambda (task-id received)
                    (push (cons task-id received) hook-calls)))
        (find-file (expand-file-name "src/theme.ts" branch-a))
        (should (equal (buffer-string) "export const color = \"blue\";\n"))
        (agent-harbor-workspace-reroot "task-b" '("session-b"))
        (should (equal buffer-file-name (expand-file-name "src/theme.ts" branch-b)))
        (should (equal (buffer-string) "export const color = \"green\";\n"))
        (should (equal default-directory (file-name-as-directory branch-b)))
        (should (equal (caar hook-calls) "task-b"))
        (should (equal (cdar hook-calls) manifest))))))

(ert-deftest agent-harbor-workspace-clean-buffer-killed-for-deleted-entry ()
  (agent-harbor-workspace-test--with-temp-branches "deleted-buffer"
    (write-region "branch a only\n" nil
                  (expand-file-name "src/removed.ts" branch-a))
    (let ((manifest '((from_branch . "branch-a")
                      (to_branch . "branch-b")
                      (changes . [((path . "src/removed.ts")
                                   (kind . "deleted"))]))))
      (cl-letf (((symbol-function 'agent-harbor-rest-list-branches-raw)
                 (lambda (session-id &optional _base-url)
                   (when (equal session-id "session-b")
                     `(((id . "branch-b")
                        (sessionId . "session-b")
                        (workspacePath . ,branch-b)
                        (updatedAt . "2026-05-15T00:00:00Z"))))))
                ((symbol-function 'agent-harbor-rest-sandbox-diff)
                 (lambda (_task-id from to &optional _base-url)
                   (should (equal from "branch-a"))
                   (should (equal to "branch-b"))
                   manifest)))
        (setq agent-harbor-workspace--current-task-id "task-a"
              agent-harbor-workspace--current-branch-id "branch-a"
              agent-harbor-workspace--current-root
              (file-name-as-directory branch-a))
        (find-file (expand-file-name "src/removed.ts" branch-a))
        (let ((removed-buffer (current-buffer)))
          (should (equal (buffer-string) "branch a only\n"))
          (agent-harbor-workspace-reroot "task-b" '("session-b"))
          (should-not (buffer-live-p removed-buffer)))))))

(ert-deftest agent-harbor-workspace-tree-replaced-descendant-kills-buffer ()
  (agent-harbor-workspace-test--with-temp-branches "tree-replaced-buffer"
    (write-region "export const color = \"blue\";\n" nil
                  (expand-file-name "src/theme.ts" branch-a))
    (delete-directory (expand-file-name "src" branch-b) t)
    (write-region "src is now a file\n" nil (expand-file-name "src" branch-b))
    (let ((manifest '((from_branch . "branch-a")
                      (to_branch . "branch-b")
                      (changes . [((path . "src")
                                   (kind . "tree-replaced"))]))))
      (cl-letf (((symbol-function 'agent-harbor-rest-list-branches-raw)
                 (lambda (session-id &optional _base-url)
                   (when (equal session-id "session-b")
                     `(((id . "branch-b")
                        (sessionId . "session-b")
                        (workspacePath . ,branch-b)
                        (updatedAt . "2026-05-15T00:00:00Z"))))))
                ((symbol-function 'agent-harbor-rest-sandbox-diff)
                 (lambda (_task-id from to &optional _base-url)
                   (should (equal from "branch-a"))
                   (should (equal to "branch-b"))
                   manifest)))
        (setq agent-harbor-workspace--current-task-id "task-a"
              agent-harbor-workspace--current-branch-id "branch-a"
              agent-harbor-workspace--current-root
              (file-name-as-directory branch-a))
        (find-file (expand-file-name "src/theme.ts" branch-a))
        (let ((theme-buffer (current-buffer)))
          (should (equal (buffer-string) "export const color = \"blue\";\n"))
          (agent-harbor-workspace-reroot "task-b" '("session-b"))
          (should-not (buffer-live-p theme-buffer)))))))

(ert-deftest agent-harbor-workspace-stashes-and-restores-dirty-buffer ()
  (agent-harbor-workspace-test--with-temp-branches "stash-restore"
    (write-region "clean a\n" nil (expand-file-name "src/theme.ts" branch-a))
    (write-region "clean b\n" nil (expand-file-name "src/theme.ts" branch-b))
    (let ((agent-harbor-on-switch-modified 'stash)
          (stored nil))
      (cl-letf (((symbol-function 'agent-harbor-rest-list-branches-raw)
                 (lambda (session-id &optional _base-url)
                   (pcase session-id
                     ("session-a" `(((id . "branch-a")
                                     (sessionId . "session-a")
                                     (workspacePath . ,branch-a)
                                     (updatedAt . "2026-05-15T00:00:00Z"))))
                     ("session-b" `(((id . "branch-b")
                                     (sessionId . "session-b")
                                     (workspacePath . ,branch-b)
                                     (updatedAt . "2026-05-15T00:00:01Z")))))))
                ((symbol-function 'agent-harbor-rest-sandbox-diff)
                 (lambda (_task-id _from _to &optional _base-url)
                   '((changes . [((path . "src/theme.ts") (kind . "modified"))]))))
                ((symbol-function 'agent-harbor-rest-stash-buffer)
                 (lambda (task-id path bytes &optional _base-url)
                   (setq stored `((task . ,task-id)
                                  (path . ,path)
                                  (bytes . ,bytes)))
                   '((stored . t))))
                ((symbol-function 'agent-harbor-rest-get-stash-buffer)
                 (lambda (task-id path &optional _base-url)
                   (should (equal task-id "task-a"))
                   (should (equal path "src/theme.ts"))
                   (alist-get 'bytes stored))))
        (setq agent-harbor-workspace--current-task-id "task-a"
              agent-harbor-workspace--current-branch-id "branch-a"
              agent-harbor-workspace--current-root
              (file-name-as-directory branch-a))
        (find-file (expand-file-name "src/theme.ts" branch-a))
        (erase-buffer)
        (insert "dirty branch a content\n")
        (set-buffer-modified-p t)
        (agent-harbor-workspace-reroot "task-b" '("session-b"))
        (should (equal (alist-get 'task stored) "task-a"))
        (should (equal (alist-get 'path stored) "src/theme.ts"))
        (should (equal (buffer-string) "clean b\n"))
        (agent-harbor-workspace-reroot "task-a" '("session-a"))
        (should (equal buffer-file-name (expand-file-name "src/theme.ts" branch-a)))
        (should (equal (buffer-string) "dirty branch a content\n"))
        (should (buffer-modified-p))))))

(provide 'agent-harbor-workspace-test)

;;; agent-harbor-workspace-test.el ends here
