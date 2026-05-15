-- Copyright 2026 Schelling Point Labs Inc
-- SPDX-License-Identifier: AGPL-3.0-only

local M = {}

function M.host()
  if vim.env.ZELLIJ then
    return "zellij"
  end
  if vim.env.TMUX then
    return "tmux"
  end
  if vim.env.WEZTERM_PANE then
    return "wezterm"
  end
  if vim.env.KITTY_WINDOW_ID then
    return "kitty"
  end
  return "native"
end

return M
