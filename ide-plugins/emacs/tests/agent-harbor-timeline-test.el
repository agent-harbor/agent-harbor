;;; agent-harbor-timeline-test.el --- Tests for timeline helpers -*- lexical-binding: t; -*-

;; Copyright 2026 Schelling Point Labs Inc
;; SPDX-License-Identifier: AGPL-3.0-only

;;; Code:

(require 'ert)
(require 'agent-harbor-timeline)

(ert-deftest agent-harbor-timeline-decodes-byte-array-events ()
  (let* ((event '((type . "file_edit")
                  (timestamp . 2)
                  (file_path . (115 114 99 47 108 105 98 46 114 115))))
         (cards (agent-harbor-timeline-cards `(("session-1" . (,event))))))
    (should (= (length cards) 1))
    (should (equal (alist-get 'type (car cards)) "edited"))
    (should (string-match-p "src/lib.rs" (alist-get 'text (car cards))))))

(ert-deftest agent-harbor-timeline-sorts-cards-by_timestamp ()
  (let* ((early '((type . "thought") (timestamp . 1) (thought . "first")))
         (late '((type . "thought") (timestamp . 3) (thought . "last")))
         (cards (agent-harbor-timeline-cards `(("session-1" . (,late ,early))))))
    (should (equal (mapcar (lambda (card) (alist-get 'text card)) cards)
                   '("first" "last")))))

(provide 'agent-harbor-timeline-test)

;;; agent-harbor-timeline-test.el ends here
