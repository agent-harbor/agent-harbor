;;; agent-harbor-task-prompt-test.el --- Task-prompt mode tests -*- lexical-binding: t; -*-

;; Copyright 2026 Schelling Point Labs Inc
;; SPDX-License-Identifier: AGPL-3.0-only

;;; Commentary:

;; Covers the two halves of the external-editor task-prompt contract:
;;
;;   1. Recognition -- an `ah'-produced scratch file name, and only such a name,
;;      activates `agent-harbor-task-prompt-mode'.
;;   2. Completion  -- `/` and `@` produce the candidates `ah autocomplete`
;;      reports, replacing the span `ah' reports.
;;
;; The completion tests drive the real `ah' binary, whose path comes from
;; AH_TASK_PROMPT_TEST_AH.  Without it they skip rather than assert against a
;; stub, because a stub would not catch the thing most likely to break: the
;; wire shape between the two sides.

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

(require 'ert)
(require 'agent-harbor-task-prompt)

(defun agent-harbor-task-prompt-test--ah ()
  "Return the `ah' binary under test, or skip."
  (let ((binary (getenv "AH_TASK_PROMPT_TEST_AH")))
    (unless (and binary (file-executable-p binary))
      (ert-skip "AH_TASK_PROMPT_TEST_AH is not set to an executable `ah'"))
    binary))

(defun agent-harbor-task-prompt-test--repo ()
  "Create a throwaway git repository with tracked files and return its root."
  (let ((root (make-temp-file "agent-harbor-prompt-repo" t)))
    (dolist (file '("src/editor.rs" "src/main.rs" "docs/readme.md"))
      (let ((path (expand-file-name file root)))
        (make-directory (file-name-directory path) t)
        (with-temp-file path (insert "fixture\n"))))
    (let ((default-directory (file-name-as-directory root)))
      (dolist (args '(("init" "--quiet")
                      ("config" "user.email" "test@example.com")
                      ("config" "user.name" "Test")
                      ("add" "-A")))
        (apply #'process-file "git" nil nil nil args)))
    root))

(defmacro agent-harbor-task-prompt-test--with-prompt (name text &rest body)
  "Run BODY in a prompt buffer visiting NAME and containing TEXT.
Point is left at the end of TEXT."
  (declare (indent 2))
  `(let* ((dir (make-temp-file "agent-harbor-prompt" t))
          (file (expand-file-name ,name dir)))
     (unwind-protect
         (with-temp-buffer
           (setq buffer-file-name file)
           (insert ,text)
           (agent-harbor-task-prompt-mode)
           ,@body)
       (delete-directory dir t))))

;;; Recognition

(ert-deftest agent-harbor-task-prompt-recognizes-scratch-file-names ()
  "An `ah'-produced scratch file name maps to the task-prompt mode."
  (dolist (case '(("/tmp/agent-harbor/ah-task-prompt-4242-aB3xY9kLmN.ahtask" . task)
                  ("/tmp/agent-harbor/ah-plan-prompt-4242-aB3xY9kLmN.ahplan" . plan)
                  ;; The dedicated subdirectory is advisory: `ah' falls back to
                  ;; the bare temp directory, so the basename must be enough.
                  ("/tmp/ah-task-prompt-1-x.ahtask" . task)
                  ("/var/folders/zz/T/ah-task-prompt-99-QQQ.ahtask" . task)))
    (let ((path (car case)))
      (should (agent-harbor-task-prompt-file-p path))
      (should (eq (agent-harbor-task-prompt-kind path) (cdr case)))
      (should (eq (cdr (assoc path auto-mode-alist #'string-match-p))
                  #'agent-harbor-task-prompt-mode)))))

(ert-deftest agent-harbor-task-prompt-rejects-near-miss-names ()
  "The extension alone, or the prefix alone, must not activate the mode."
  (dolist (path '("/tmp/notes.ahtask"
                  "/tmp/plan.ahplan"
                  "/tmp/ah-task-prompt-1-x.txt"
                  ;; Prefix and extension must agree.
                  "/tmp/ah-task-prompt-1-x.ahplan"
                  "/tmp/ah-plan-prompt-1-x.ahtask"
                  ;; No pid segment.
                  "/tmp/ah-task-prompt-x.ahtask"
                  "/tmp/tmpXXXXXX"))
    (should-not (agent-harbor-task-prompt-file-p path))
    (should-not (agent-harbor-task-prompt-kind path))
    ;; Assert only that OUR entry does not claim the path: a near-miss name
    ;; like `foo.txt' legitimately matches `text-mode' further down the list.
    (should-not
     (eq (cdr (assoc path auto-mode-alist #'string-match-p))
         #'agent-harbor-task-prompt-mode))))

(ert-deftest agent-harbor-task-prompt-mode-sets-up-the-buffer ()
  "The mode comments like the hint block and installs its own capf."
  (agent-harbor-task-prompt-test--with-prompt
      "ah-task-prompt-1-abcdefghij.ahtask" "hello"
    (should (eq major-mode 'agent-harbor-task-prompt-mode))
    (should (equal comment-start "# "))
    (should (equal completion-at-point-functions
                   (list #'agent-harbor-task-prompt-completion-at-point)))
    (should (equal (alist-get 'agent-harbor-task-prompt
                              completion-category-overrides)
                   '((styles agent-harbor-task-prompt))))))

;;; Trigger detection

(ert-deftest agent-harbor-task-prompt-detects-dashboard-triggers ()
  "`/', `~' and `@' open a menu only at a token start."
  (dolist (case '(("@edi" . t)
                  ("fix @src/li" . t)
                  ("see /etc/ho" . t)
                  ("see \"/etc" . t)
                  ("use ~/bin" . t)
                  ("/" . t)
                  ;; Mid-token triggers stay literal.
                  ("src/lib.rs" . nil)
                  ("user@example.com" . nil)
                  ("a~b" . nil)
                  ;; Nothing to complete.
                  ("plain prose" . nil)
                  ("trailing space " . nil)))
    (agent-harbor-task-prompt-test--with-prompt
        "ah-task-prompt-1-abcdefghij.ahtask" (car case)
      (should (eq (and (agent-harbor-task-prompt--trigger-at-point-p) t)
                  (cdr case))))))

;;; Completion against the real `ah'

(ert-deftest agent-harbor-task-prompt-completes-workspace-files ()
  "`@' candidates come from `ah' and replace the whole token."
  (let* ((binary (agent-harbor-task-prompt-test--ah))
         (repo (agent-harbor-task-prompt-test--repo)))
    (unwind-protect
        (agent-harbor-task-prompt-test--with-prompt
            "ah-task-prompt-1-abcdefghij.ahtask" "please read @editor"
          (let ((agent-harbor-task-prompt-ah-command binary)
                (process-environment
                 (cons (concat "AH_PROMPT_WORKSPACE=" repo) process-environment)))
            (should (equal (agent-harbor-task-prompt-workspace) repo))
            (let ((found (agent-harbor-task-prompt-candidates)))
              (should found)
              (cl-destructuring-bind (start end candidates kinds) found
                ;; The replaced span starts at the `@', not after it.
                (should (equal (char-after start) ?@))
                (should (equal end (point)))
                (should (member "@src/editor.rs" candidates))
                (should (equal (cdr (assoc "@src/editor.rs" kinds))
                               "workspace-file"))
                (dolist (candidate candidates)
                  (should (string-prefix-p "@" candidate)))))))
      (delete-directory repo t))))

(ert-deftest agent-harbor-task-prompt-completion-at-point-inserts-a-candidate ()
  "A full `completion-at-point' round trip replaces the token in the buffer.

This is the test that proves the pass-through completion style works: with
Emacs's default styles every fuzzy candidate would be filtered out and the
buffer would be left untouched."
  (let* ((binary (agent-harbor-task-prompt-test--ah))
         (repo (agent-harbor-task-prompt-test--repo)))
    (unwind-protect
        (agent-harbor-task-prompt-test--with-prompt
            "ah-task-prompt-1-abcdefghij.ahtask" "please read @src/editor.r"
          (let ((agent-harbor-task-prompt-ah-command binary)
                (process-environment
                 (cons (concat "AH_PROMPT_WORKSPACE=" repo) process-environment)))
            (completion-at-point)
            (should (equal (buffer-string) "please read @src/editor.rs"))))
      (delete-directory repo t))))

(ert-deftest agent-harbor-task-prompt-completion-leaves-ambiguous-tokens-alone ()
  "With several candidates the typed token must survive untouched.

A pass-through style that reported a sole match unconditionally would
silently insert the first of many candidates."
  (let* ((binary (agent-harbor-task-prompt-test--ah))
         (repo (agent-harbor-task-prompt-test--repo)))
    (unwind-protect
        (agent-harbor-task-prompt-test--with-prompt
            "ah-task-prompt-1-abcdefghij.ahtask" "read @src/"
          (let ((agent-harbor-task-prompt-ah-command binary)
                (process-environment
                 (cons (concat "AH_PROMPT_WORKSPACE=" repo) process-environment)))
            ;; Two tracked files live under src/, so this is ambiguous.
            (should (> (length (nth 2 (agent-harbor-task-prompt-candidates))) 1))
            (save-window-excursion (completion-at-point))
            (should (equal (buffer-string) "read @src/"))))
      (delete-directory repo t))))

(ert-deftest agent-harbor-task-prompt-completes-filesystem-paths ()
  "`/' candidates are absolute paths, with directories marked by a slash."
  (let ((binary (agent-harbor-task-prompt-test--ah)))
    (agent-harbor-task-prompt-test--with-prompt
        "ah-task-prompt-1-abcdefghij.ahtask" "look at /etc/hos"
      (let ((agent-harbor-task-prompt-ah-command binary))
        (let ((found (agent-harbor-task-prompt-candidates)))
          (should found)
          (cl-destructuring-bind (start _end candidates _kinds) found
            (should (equal (char-after start) ?/))
            (should (member "/etc/hosts" candidates))
            (dolist (candidate candidates)
              (should (string-prefix-p "/" candidate)))))))))

(ert-deftest agent-harbor-task-prompt-reports-a-missing-binary ()
  "A broken `ah' is reported, not silently swallowed."
  (agent-harbor-task-prompt-test--with-prompt
      "ah-task-prompt-1-abcdefghij.ahtask" "read @editor"
    (let ((agent-harbor-task-prompt-ah-command
           "agent-harbor-definitely-not-on-path"))
      (should-not (agent-harbor-task-prompt-candidates))
      (should agent-harbor-task-prompt--last-error))))

(provide 'agent-harbor-task-prompt-test)

;;; agent-harbor-task-prompt-test.el ends here
