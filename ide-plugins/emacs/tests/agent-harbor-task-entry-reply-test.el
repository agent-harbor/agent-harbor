;;; agent-harbor-task-entry-reply-test.el --- M11 UI model tests -*- lexical-binding: t; -*-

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

(require 'ert)
(require 'agent-harbor-task-entry)
(require 'agent-harbor-reply)

(defun agent-harbor-m11-test--log (name)
  "Write a minimal success log for NAME."
  (let* ((root (or (getenv "TMPDIR") default-directory))
         (dir (expand-file-name "agent-harbor-ert" root))
         (file (expand-file-name (concat name ".log") dir)))
    (make-directory dir t)
    (with-temp-file file
      (insert (format "%s passed\n" name)))))

(ert-deftest agent-harbor-task-entry-builds-create-task-payload ()
  (let ((agent-harbor-task-entry-agent-version "latest")
        (agent-harbor-task-entry-working-copy-mode "in_place")
        (agent-harbor-task-entry-task-executor-engine "agent-harbor")
        (agent-harbor-task-entry-acp-command-binary "/repo/target/debug/mock-agent")
        (agent-harbor-task-entry-acp-command-args '("--scenario" "single.yaml"))
        (agent-harbor-task-entry-llm-provider
         '((apiStyle . "anthropic")
           (baseUrl . "http://127.0.0.1:43123")
           (apiKey . "test-key")
           (model . "old-model"))))
    (with-temp-buffer
      (agent-harbor-task-entry-mode)
      (setq agent-harbor-task-entry--fields
            '((prompt . " Implement editor task flow ")
              (title . "Editor-created task")
              (workspace . "/workspace/project")
              (branch . "feature/editor-m11")
              (agent-type . "acp")
              (model . "test-model")
              (agent-count . 2)))
      (let* ((payload (agent-harbor-task-entry-build-payload))
             (agent (aref (alist-get 'agents payload) 0)))
        (should (equal (alist-get 'prompt payload) "Implement editor task flow"))
        (should (equal (alist-get 'repo payload)
                       '((mode . "none") (branch . "feature/editor-m11"))))
        (should (equal (alist-get 'workspace_path payload) "/workspace/project"))
        (should (equal (alist-get 'type agent) "acp"))
        (should (= (alist-get 'count agent) 2))
        (should (equal (alist-get 'settings agent) '((model . "test-model"))))
        (should (equal (alist-get 'acpStdioLaunchCommand agent)
                       '((binary . "/repo/target/debug/mock-agent")
                         (args . ["--scenario" "single.yaml"]))))
        (should (equal (alist-get 'llmProvider payload)
                       '((apiStyle . "anthropic")
                         (baseUrl . "http://127.0.0.1:43123")
                         (apiKey . "test-key")
                         (model . "test-model"))))
        (should (equal (alist-get 'labels payload)
                       '((agentHarbor.source . "emacs")
                         (agentHarborTaskTitle . "Editor-created task")
                         (agentHarbor.taskTitle . "Editor-created task")))))))
  (agent-harbor-m11-test--log "agent-harbor-task-entry-builds-create-task-payload"))

(ert-deftest agent-harbor-task-entry-field-navigation-cycles ()
  (with-temp-buffer
    (agent-harbor-task-entry-mode)
    (setq agent-harbor-task-entry--fields
          '((prompt . "") (title . "") (workspace . "/w") (branch . "main")
            (agent-type . "acp") (model . "m") (agent-count . 1)))
    (agent-harbor-task-entry-render)
    (goto-char (point-min))
    (should (eq (agent-harbor-task-entry-next-field) 'title))
    (should (eq (agent-harbor-task-entry-previous-field) 'prompt))
    (agent-harbor-task-entry-set-field 'prompt "Ship it")
    (should (equal (alist-get 'prompt agent-harbor-task-entry--fields) "Ship it")))
  (agent-harbor-m11-test--log "agent-harbor-task-entry-field-navigation-cycles"))

(ert-deftest agent-harbor-reply-builds-feedback-payloads ()
  (let ((question '((id . "f1") (type . "question") (status . "pending")
                    (question . "Explain?")))
        (confirmation '((id . "f2") (type . "confirmation") (status . "pending")
                        (question . "Approve?"))))
    (should (equal (agent-harbor-reply-build-payload question "  Approved  ")
                   '((response . ((text . "Approved"))))))
    (should-not (agent-harbor-reply-build-payload question "   "))
    (should (equal (agent-harbor-reply-build-payload confirmation "Reviewed")
                   '((response . ((confirmed . t))) (comment . "Reviewed"))))
    (should (equal (agent-harbor-reply-quick-payload confirmation nil "No")
                   '((response . ((confirmed . :false))) (comment . "No")))))
  (agent-harbor-m11-test--log "agent-harbor-reply-builds-feedback-payloads"))

(provide 'agent-harbor-task-entry-reply-test)

;;; agent-harbor-task-entry-reply-test.el ends here
