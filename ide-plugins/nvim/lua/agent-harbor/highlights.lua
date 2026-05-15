-- Copyright 2026 Schelling Point Labs Inc
-- SPDX-License-Identifier: AGPL-3.0-only

local M = {}

function M.setup()
  vim.api.nvim_set_hl(0, "AgentHarborConnected", { default = true, link = "DiagnosticOk" })
  vim.api.nvim_set_hl(0, "AgentHarborStarting", { default = true, link = "DiagnosticWarn" })
  vim.api.nvim_set_hl(0, "AgentHarborDisconnected", { default = true, link = "DiagnosticError" })
end

function M.group_for_state(state)
  if state == "connected" then
    return "AgentHarborConnected"
  end
  if state == "starting" then
    return "AgentHarborStarting"
  end
  return "AgentHarborDisconnected"
end

return M
