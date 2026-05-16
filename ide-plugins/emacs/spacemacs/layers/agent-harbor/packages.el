;;; packages.el --- Agent Harbor layer packages file for Spacemacs. -*- lexical-binding: t; -*-

;; Copyright 2026 Schelling Point Labs Inc
;; SPDX-License-Identifier: AGPL-3.0-only

(defconst agent-harbor-packages
  '(agent-harbor)
  "The list of Lisp packages required by the Agent Harbor layer.")

(defun agent-harbor/init-agent-harbor ()
  "Initialize the Agent Harbor package."
  (use-package agent-harbor
    :defer t
    :commands (agent-harbor)
    :init
    (spacemacs/set-leader-keys "o h" #'agent-harbor)))
