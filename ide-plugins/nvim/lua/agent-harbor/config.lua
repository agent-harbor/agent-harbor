-- Copyright 2026 Schelling Point Labs Inc
-- SPDX-License-Identifier: AGPL-3.0-only

local M = {}

local defaults = {
  daemon = {
    url = nil,
    pid_file = nil,
    poll_interval_ms = 1000,
    probe_timeout_ms = 1000,
    auto_start = false,
    executable = "ah",
    start_args = { "daemon", "serve", "--daemon-child", "--no-acp", "--no-recording" },
  },
  statusline = {
    icons = {
      connected = "●",
      starting = "◐",
      disconnected = "○",
    },
  },
}

M.options = vim.deepcopy(defaults)

local function deep_extend(base, override)
  return vim.tbl_deep_extend("force", base or {}, override or {})
end

function M.setup(opts)
  M.options = deep_extend(vim.deepcopy(defaults), opts or {})
  return M.options
end

function M.get()
  return M.options
end

return M
