-- Copyright 2026 Schelling Point Labs Inc
-- SPDX-License-Identifier: AGPL-3.0-only

local M = {}

function M.side_panel_state()
  return require("agent-harbor.panel").side_panel_state()
end

function M.workspace_state()
  return require("agent-harbor.workspace").test_state()
end

function M.scm_state(root)
  return require("agent-harbor.scm").test_state(root)
end

return M
