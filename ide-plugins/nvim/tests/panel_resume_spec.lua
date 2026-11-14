-- Copyright 2026 Schelling Point Labs Inc
-- SPDX-License-Identifier: AGPL-3.0-only
--
-- Headless checks for how the Neovim panel shows a stopped or interrupted
-- session and the resume action it offers for one (operator decision
-- 2026-11-12, specs/Session-Activity-States.md § How an execution ends,
-- decision 5).
--
-- Run with:
--
--   nvim --headless --noplugin \
--     --cmd 'set rtp^=ide-plugins/nvim' \
--     -l ide-plugins/nvim/tests/panel_resume_spec.lua
--
-- The REST client is stubbed at `rest.bytes_request`, the one call the resume
-- action makes, so no daemon is needed. Each check writes its own log under
-- $TMPDIR/agent-harbor-nvim-tests/; a failure prints the log's path.

local failures = {}
local passed = 0
local log_dir = (vim.env.TMPDIR or "/tmp") .. "/agent-harbor-nvim-tests"
vim.fn.mkdir(log_dir, "p")

local function check(name, fn)
  local log_path = ("%s/%s-%d-%d.log"):format(log_dir, name:gsub("[^%w]+", "-"), vim.fn.getpid(), vim.uv.hrtime())
  local log = {}
  local ok, err = pcall(fn, function(entry)
    table.insert(log, vim.inspect(entry))
  end)
  table.insert(log, ok and "PASS" or ("FAIL " .. tostring(err)))
  vim.fn.writefile(log, log_path)
  if ok then
    passed = passed + 1
    print(("ok    %s"):format(name))
  else
    table.insert(failures, name)
    print(("FAIL  %s: %s (log: %s, %d bytes)"):format(name, tostring(err), log_path, vim.fn.getfsize(log_path)))
  end
end

local function assert_eq(actual, expected, message)
  if not vim.deep_equal(actual, expected) then
    error(("%s: expected %s, got %s"):format(message or "mismatch", vim.inspect(expected), vim.inspect(actual)), 2)
  end
end

local function assert_true(value, message)
  if not value then
    error(message or "expected a truthy value", 2)
  end
end

local panel = require("agent-harbor.panel")
local rest = require("agent-harbor.rest")
local daemon = require("agent-harbor.daemon")
require("agent-harbor.highlights").setup()

--- Make the panel hold one task `task-1` whose sessions are `sessions`.
local function with_task(sessions)
  panel.state.tasks = { { id = "task-1", status = "pending" } }
  panel.state.task_sessions = { ["task-1"] = sessions }
  panel.state.session_events = {}
  panel.state.task_feedback = {}
  panel.state.selected_task_id = "task-1"
  panel.state.selected_stream_session_id = nil
  daemon.endpoint = "http://127.0.0.1:9"
end

--- Render the panel into a scratch buffer; return its lines and the
--- highlight groups of the extmarks on the first task row.
local function render_row()
  local bufnr = vim.api.nvim_create_buf(false, true)
  panel.state.bufnr = bufnr
  panel.state.winid = nil
  panel.render()
  local lines = vim.api.nvim_buf_get_lines(bufnr, 0, -1, false)
  -- The first task row follows the accordion header.
  local row
  for index, line in ipairs(lines) do
    if row == nil and line:find("Active Tasks", 1, true) then
      row = index + 1
    end
  end
  local groups = {}
  if row then
    for _, mark in ipairs(vim.api.nvim_buf_get_extmarks(bufnr, -1, { row - 1, 0 }, { row - 1, -1 }, { details = true })) do
      table.insert(groups, mark[4].hl_group)
    end
  end
  panel.state.bufnr = nil
  vim.api.nvim_buf_delete(bufnr, { force = true })
  return row and lines[row] or nil, groups, lines
end

--- Run `fn` with the REST call and the follow-up refresh stubbed; return the
--- requests made and the notifications shown.
local stub = { timeouts = {}, refreshes = 0, respond = nil }

local function with_stubbed_rest(fn, respond)
  local requests, notices = {}, {}
  stub.timeouts, stub.refreshes = {}, 0
  local saved_request, saved_refresh, saved_notify = rest.bytes_request, panel.refresh, vim.notify
  rest.bytes_request = function(method, url, _, opts)
    table.insert(requests, { method, url })
    table.insert(stub.timeouts, opts and opts.timeout_ms or false)
    if respond then
      return respond()
    end
    return ""
  end
  panel.refresh = function()
    stub.refreshes = stub.refreshes + 1
  end
  vim.notify = function(message, level)
    table.insert(notices, { message, level })
  end
  local ok, result = pcall(fn)
  rest.bytes_request, panel.refresh, vim.notify = saved_request, saved_refresh, saved_notify
  if not ok then
    error(result, 0)
  end
  return requests, notices, result
end

check("stopped is its own state, not failed", function(log)
  with_task({ { id = "s-1", status = "stopped" } })
  local state = panel.side_panel_state()
  local row, groups = render_row()
  log({ state = state.focusedStatus, row = row, groups = groups })
  assert_eq(state.focusedStatus, "stopped", "focused status")
  assert_eq(panel.is_failure_status("stopped"), false, "stopped is not a failure")
  assert_true(row and row:match("^%* stopped %(resumable%)  "), "row shows stopped (resumable): " .. tostring(row))
  assert_true(vim.tbl_contains(groups, "AgentHarborStatusStopped"), "row uses the stopped highlight")
  assert_true(not vim.tbl_contains(groups, "AgentHarborStatusFailed"), "row does not use the failure highlight")
end)

check("interrupted is its own state, not failed", function(log)
  with_task({ { id = "s-1", status = "interrupted" } })
  local state = panel.side_panel_state()
  local row, groups = render_row()
  log({ state = state.focusedStatus, row = row, groups = groups })
  assert_eq(state.focusedStatus, "interrupted", "focused status")
  assert_eq(panel.is_failure_status("interrupted"), false, "interrupted is not a failure")
  assert_true(row and row:match("^%* interrupted %(resumable%)  "), "row shows interrupted: " .. tostring(row))
  assert_true(vim.tbl_contains(groups, "AgentHarborStatusInterrupted"), "row uses the interrupted highlight")
  assert_eq(panel.status_highlight("failed"), "AgentHarborStatusFailed", "failed keeps the failure highlight")
end)

check("resumable is exactly stopped and interrupted", function(log)
  local result = {}
  for _, status in ipairs({ "stopped", "interrupted", "failed", "cancelled", "completed", "running" }) do
    result[status] = panel.is_session_resumable({ id = "s", status = status })
  end
  log(result)
  assert_eq(result, {
    stopped = true,
    interrupted = true,
    failed = false,
    cancelled = false,
    completed = false,
    running = false,
  }, "resumable statuses")
end)

check("an explicit resumable=false is honoured", function(log)
  local flagged = { id = "s-1", status = "stopped", resumable = false }
  assert_eq(panel.is_session_resumable(flagged), false, "explicit false")
  assert_eq(panel.is_session_resumable({ id = "s-2", status = "failed", resumable = true }), true, "explicit true")
  with_task({ flagged })
  local row = render_row()
  local state = panel.side_panel_state()
  log({ row = row, resumable = state.focusedResumable })
  assert_true(row and row:match("^%* stopped  "), "row shows stopped without the marker: " .. tostring(row))
  assert_eq(state.focusedResumable, false, "focusedResumable")
end)

check("resume posts for a resumable session", function(log)
  with_task({ { id = "s-1", status = "completed" }, { id = "s-2", status = "interrupted" } })
  local requests, notices, result = with_stubbed_rest(function()
    return panel.resume_session("task-1")
  end)
  log({ requests = requests, notices = notices, result = result })
  assert_eq(requests, { { "POST", "http://127.0.0.1:9/api/v1/sessions/s-2/resume" } }, "requests")
  assert_eq(result, "s-2", "resumed session")
end)

check("resume refuses a non-resumable session", function(log)
  local all_requests, all_notices = {}, {}
  for _, sessions in ipairs({
    { { id = "s-1", status = "failed" } },
    { { id = "s-1", status = "cancelled" } },
    { { id = "s-1", status = "completed" } },
    { { id = "s-1", status = "running" } },
    { { id = "s-1", status = "stopped", resumable = false } },
  }) do
    with_task(sessions)
    local requests, notices, result = with_stubbed_rest(function()
      return panel.resume_session("task-1")
    end)
    vim.list_extend(all_requests, requests)
    vim.list_extend(all_notices, notices)
    assert_eq(result, nil, "no session resumed")
    assert_true(#notices == 1 and notices[1][1]:find("not resumable", 1, true), "refusal message")
  end
  log({ requests = all_requests, notices = all_notices })
  assert_eq(all_requests, {}, "no request for a non-resumable session")
end)

check("resume picks the newest session whatever the order", function(log)
  -- Newest first in the list: taking the LAST one as the newest resumes the
  -- old execution.
  with_task({
    { id = "s-new", status = "stopped", started_at = "2026-11-14T12:00:00Z" },
    { id = "s-old", status = "interrupted", started_at = "2026-11-14T09:00:00Z" },
  })
  local requests = with_stubbed_rest(function()
    return panel.resume_session("task-1")
  end)
  log({ requests = requests, status = panel.side_panel_state().focusedStatus })
  assert_eq(requests, { { "POST", "http://127.0.0.1:9/api/v1/sessions/s-new/resume" } }, "requests")
  assert_eq(panel.side_panel_state().focusedStatus, "stopped", "focused status")
end)

check("resume refuses beside a live sibling", function(log)
  local all = {}
  for _, live in ipairs({ "resuming", "provisioning", "stopping", "pausing" }) do
    with_task({
      { id = "s-stopped", status = "stopped", started_at = "2026-11-14T09:00:00Z" },
      { id = "s-live", status = live, started_at = "2026-11-14T10:00:00Z" },
    })
    local requests, _, result = with_stubbed_rest(function()
      return panel.resume_session("task-1")
    end)
    assert_eq(result, nil, live .. ": no session resumed")
    assert_eq(panel.side_panel_state().focusedResumable, false, live .. ": not resumable")
    vim.list_extend(all, requests)
  end
  log({ requests = all })
  assert_eq(all, {}, "no request beside a live sibling")
end)

check("failed plus stopped shows stopped (resumable)", function(log)
  -- The failed session is the newer one and listed first.
  with_task({
    { id = "s-failed", status = "failed", started_at = "2026-11-14T10:05:00Z" },
    { id = "s-stopped", status = "stopped", started_at = "2026-11-14T10:00:00Z" },
  })
  local row, groups = render_row()
  local state = panel.side_panel_state()
  log({ row = row, groups = groups, status = state.focusedStatus })
  assert_eq(state.focusedStatus, "stopped", "focused status")
  assert_true(row and row:match("^%* stopped %(resumable%)  "), "row: " .. tostring(row))
  assert_true(not vim.tbl_contains(groups, "AgentHarborStatusFailed"), "no failure highlight")
end)

check("resume waits long, and a timeout is requested, not failed", function(log)
  with_task({ { id = "s-1", status = "stopped" } })
  local requests, notices, result = with_stubbed_rest(function()
    return panel.resume_session("task-1")
  end, function()
    error("curl byte request failed for http://x/resume: curl: (28) Operation timed out after 90000 milliseconds")
  end)
  log({ requests = requests, notices = notices, result = result, timeouts = stub.timeouts })
  assert_true(type(stub.timeouts[1]) == "number" and stub.timeouts[1] >= 60000, "long timeout")
  assert_eq(result, "s-1", "resume reported as requested")
  assert_true(
    #notices == 1 and notices[1][1]:find("requested; the server has not confirmed yet", 1, true),
    "timeout message"
  )
  assert_eq(stub.refreshes, 1, "refreshed anyway")
end)

check("a failed resume is a message, not a Lua error", function(log)
  with_task({ { id = "s-1", status = "stopped" } })
  local _, notices, result = with_stubbed_rest(function()
    return panel.resume_session("task-1")
  end, function()
    error("curl byte request failed for http://x/resume: HTTP 500")
  end)
  log({ notices = notices, result = result })
  assert_eq(result, nil, "nothing resumed")
  assert_true(#notices == 1 and notices[1][1]:find("could not resume", 1, true), "failure message")
  assert_eq(notices[1][2], vim.log.levels.ERROR, "error level")
end)

check("<CR> on [Resume] resumes, not shares", function(log)
  with_task({ { id = "s-1", status = "stopped" } })
  local bufnr = vim.api.nvim_create_buf(false, true)
  vim.api.nvim_set_current_buf(bufnr)
  panel.state.bufnr = bufnr
  panel.state.winid = vim.api.nvim_get_current_win()
  panel.render()
  local lines = vim.api.nvim_buf_get_lines(bufnr, 0, -1, false)
  local resume_row
  for index, line in ipairs(lines) do
    if line:find("[Resume]", 1, true) then
      resume_row = index
    end
  end
  assert_true(resume_row ~= nil, "a [Resume] line is rendered")
  vim.api.nvim_win_set_cursor(0, { resume_row, 10 })
  local shared = false
  local saved_share = panel.share_task
  panel.share_task = function()
    shared = true
  end
  local requests = with_stubbed_rest(function()
    panel.select_task_at_cursor()
  end)
  panel.share_task = saved_share
  panel.state.bufnr, panel.state.winid = nil, nil
  vim.api.nvim_buf_delete(bufnr, { force = true })
  log({ requests = requests, shared = shared, line = lines[resume_row] })
  assert_eq(shared, false, "did not share")
  assert_eq(requests, { { "POST", "http://127.0.0.1:9/api/v1/sessions/s-1/resume" } }, "resumed")
end)

check("resume is bound in the panel and as a command", function(log)
  local bufnr = vim.api.nvim_create_buf(false, true)
  vim.api.nvim_set_current_buf(bufnr)
  vim.cmd("runtime ftplugin/agent-harbor.lua")
  local mapping = vim.fn.maparg("C", "n", false, true)
  require("agent-harbor.config").setup({})
  require("agent-harbor").define_commands()
  log({ mapping = mapping, command = vim.fn.exists(":AgentHarborResume") })
  assert_eq(mapping.buffer, 1, "C is a buffer-local panel mapping")
  assert_eq(vim.fn.exists(":AgentHarborResume"), 2, ":AgentHarborResume exists")
  vim.api.nvim_buf_delete(bufnr, { force = true })
end)

print(("\n%d passed, %d failed"):format(passed, #failures))
if #failures > 0 then
  vim.cmd("cquit 1")
end
vim.cmd("qall!")
