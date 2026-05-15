;;; agent-harbor.el --- Agent Harbor editor integration -*- lexical-binding: t; -*-

;; Copyright 2026 Schelling Point Labs Inc
;; SPDX-License-Identifier: AGPL-3.0-only

;; Package-Requires: ((emacs "29.1"))
;;; Commentary:

;; Emacs package scaffold for Agent Harbor.  M9 provides daemon discovery, REST
;; plumbing, SSE plumbing, model mirrors, and a placeholder Agent Harbor buffer.

;;; Code:

(require 'agent-harbor-daemon)
(require 'agent-harbor-events)
(require 'agent-harbor-faces)
(require 'agent-harbor-models)
(require 'agent-harbor-rest)
(require 'agent-harbor-sse)

(defgroup agent-harbor nil
  "Agent Harbor editor integration."
  :group 'tools)

(defcustom agent-harbor-buffer-name "*Agent Harbor*"
  "Name of the Agent Harbor buffer."
  :type 'string
  :group 'agent-harbor)

(defun agent-harbor-header-line ()
  "Return the Agent Harbor header-line indicator."
  (pcase agent-harbor-daemon-state
    ('connected (propertize "AH ● connected" 'face 'agent-harbor-header-connected))
    ('starting (propertize "AH ● starting" 'face 'agent-harbor-header-starting))
    (_ (propertize "AH ● disconnected" 'face 'agent-harbor-header-disconnected))))

(defun agent-harbor--install-header-line ()
  "Install the Agent Harbor header line in the current buffer."
  (setq-local header-line-format '((:eval (agent-harbor-header-line)))))

;;;###autoload
(defun agent-harbor ()
  "Open the placeholder Agent Harbor buffer."
  (interactive)
  (let ((buffer (get-buffer-create agent-harbor-buffer-name)))
    (with-current-buffer buffer
      (let ((inhibit-read-only t))
        (erase-buffer)
        (insert "Agent Harbor\n\nEditor sidebar rendering arrives in a later milestone.\n")
        (special-mode))
      (agent-harbor--install-header-line))
    (agent-harbor-daemon-start-monitor)
    (pop-to-buffer buffer)))

(provide 'agent-harbor)

;;; agent-harbor.el ends here
