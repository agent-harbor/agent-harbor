;;; agent-harbor-models-test.el --- Tests for Agent Harbor model mapping -*- lexical-binding: t; -*-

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
(require 'json)
(require 'agent-harbor-models)

(ert-deftest agent-harbor-models-task-fields-map-from-json ()
  (let* ((json (json-parse-string
                "{\"id\":\"task-1\",\"prompt\":\"Fix it\",\"loop_type\":\"ONE_OFF\",\"loop_state\":null,\"iteration\":2,\"status\":\"running\",\"workspace_path\":\"/tmp/w\",\"session_count\":3,\"created_at\":\"2026-05-15T00:00:00Z\",\"updated_at\":\"2026-05-15T00:01:00Z\",\"links\":{\"self\":\"/api/v1/tasks/task-1\"},\"phase\":\"implementation\",\"executive_summary\":\"Working\",\"elapsed_ms\":42}"
                :object-type 'alist :array-type 'list :null-object nil))
         (task (agent-harbor-models-task-from-json json)))
    (should (equal (agent-harbor-task-id task) "task-1"))
    (should (equal (agent-harbor-task-loop-type task) "ONE_OFF"))
    (should (equal (agent-harbor-task-workspace-path task) "/tmp/w"))
    (should (= (agent-harbor-task-session-count task) 3))
    (should (equal (agent-harbor-task-executive-summary task) "Working"))))

(ert-deftest agent-harbor-models-session-fields-map-from-json ()
  (let* ((json (json-parse-string
                "{\"id\":\"session-1\",\"tenant_id\":\"tenant\",\"project_id\":\"project\",\"task\":{\"id\":\"task-1\"},\"agent\":{\"type\":\"codex\"},\"runtime\":{\"type\":\"local\"},\"workspace\":{\"path\":\"/tmp/w\"},\"vcs\":{\"type\":\"git\"},\"sandbox\":{\"enabled\":true},\"llmProvider\":{\"apiStyle\":\"anthropic\"},\"status\":\"running\",\"started_at\":\"2026-05-15T00:00:00Z\",\"ended_at\":null,\"parentSessionIds\":[\"parent\"],\"continuesFrom\":\"previous\",\"links\":{\"events\":\"/events\"}}"
                :object-type 'alist :array-type 'list :null-object nil))
         (session (agent-harbor-models-session-from-json json)))
    (should (equal (agent-harbor-session-id session) "session-1"))
    (should (equal (agent-harbor-session-tenant-id session) "tenant"))
    (should (equal (agent-harbor-session-status session) "running"))
    (should (equal (agent-harbor-session-parent-session-ids session) '("parent")))
    (should (equal (agent-harbor-session-continues-from session) "previous"))))

(ert-deftest agent-harbor-models-activity-fields-map-from-json ()
  (let* ((json (json-parse-string
                "{\"id\":\"event-1\",\"type\":\"status\",\"timestamp\":\"2026-05-15T00:00:00Z\",\"session_id\":\"session-1\",\"task_id\":\"task-1\",\"summary\":\"Started\"}"
                :object-type 'alist :array-type 'list))
         (activity (agent-harbor-models-activity-from-json json)))
    (should (equal (agent-harbor-activity-id activity) "event-1"))
    (should (equal (agent-harbor-activity-type activity) "status"))
    (should (equal (agent-harbor-activity-session-id activity) "session-1"))
    (should (equal (agent-harbor-activity-summary activity) "Started"))))

(provide 'agent-harbor-models-test)

;;; agent-harbor-models-test.el ends here
