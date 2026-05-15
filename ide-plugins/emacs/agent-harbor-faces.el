;;; agent-harbor-faces.el --- Agent Harbor faces -*- lexical-binding: t; -*-

;; Copyright 2026 Schelling Point Labs Inc
;; SPDX-License-Identifier: AGPL-3.0-only

;;; Code:

(defface agent-harbor-header-connected
  '((t :inherit success :weight bold))
  "Face for a connected Agent Harbor daemon indicator."
  :group 'agent-harbor)

(defface agent-harbor-header-starting
  '((t :inherit warning :weight bold))
  "Face for a starting Agent Harbor daemon indicator."
  :group 'agent-harbor)

(defface agent-harbor-header-disconnected
  '((t :inherit error :weight bold))
  "Face for a disconnected Agent Harbor daemon indicator."
  :group 'agent-harbor)

(provide 'agent-harbor-faces)

;;; agent-harbor-faces.el ends here
