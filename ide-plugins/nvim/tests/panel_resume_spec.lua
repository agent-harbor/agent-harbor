-- Copyright 2026 Schelling Point Labs Inc
-- SPDX-License-Identifier: AGPL-3.0-only
--
-- Headless checks for how the Neovim panel shows a stopped or interrupted
-- session and the resume action it offers for one (operator decision
-- 2026-11-12, specs/Session-Activity-States.md § How an execution ends,
-- decision 5).
--
-- Run it only through the isolating runner:
--
--   ide-plugins/nvim/tests/run-isolated.sh ide-plugins/nvim/tests/panel_resume_spec.lua
--
-- The resume request's process start, `vim.system`, is stubbed, so no daemon
-- is needed; the stub completes it from a fast event, as `vim.system` does. Each check writes its own log under
-- $TMPDIR/agent-harbor-nvim-tests/; a failure prints the log's path.

-- Refuse to run outside ide-plugins/nvim/tests/run-isolated.sh, before any
-- plugin code of this repository loads: every stdpath must be under the
-- runner's isolated root, AH_IDE_TEST_ISOLATED. Only the runner (`--clean` in
-- an isolated HOME and XDG directories) keeps the user's configuration out.
-- This guard cannot: `nvim -l` itself loads neither init.lua nor plugin/
-- directories (checked with Neovim 0.12.2), but a start such as
-- `nvim -c 'luafile ...'` loads the user's config, and whatever plugin
-- manager it runs, before this file is read. The guard only stops the
-- checks from running, and writing their state, outside the runner.
do
  local isolated = vim.env.AH_IDE_TEST_ISOLATED
  local function inside(path)
    return isolated ~= nil and isolated ~= "" and vim.startswith(path, isolated .. "/")
  end
  for _, kind in ipairs({ "config", "data", "state", "cache" }) do
    if not inside(vim.fn.stdpath(kind)) then
      io.stderr:write(
        ("refusing to run: stdpath('%s') = %s is not inside an isolated test root; "
          .. "run this through ide-plugins/nvim/tests/run-isolated.sh\n"):format(kind, vim.fn.stdpath(kind))
      )
      os.exit(2)
    end
  end
end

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

local stub = { calls = {}, refreshes = 0, fast_calls = 0 }

-- Let the stub's timers and the callbacks `vim.schedule`d by the code under
-- test run.
local function drain()
  vim.wait(100, function()
    return false
  end)
end

-- Complete a stubbed `vim.system` call the way the real one does: `on_exit`
-- runs from a libuv callback, a fast event, where `vim.notify` and most of
-- the API raise E5560.
function stub.deliver(on_exit, result)
  local timer = vim.uv.new_timer()
  timer:start(0, 0, function()
    timer:close()
    on_exit(result)
  end)
end

-- The stubbed notify and refresh refuse a fast event, as the real ones do.
local function refuse_fast_event(what)
  if vim.in_fast_event() then
    stub.fast_calls = stub.fast_calls + 1
    error("E5560: " .. what .. " must not be called in a fast event context")
  end
end

--- Run `fn` with the async primitive (`vim.system`), the follow-up refresh and
--- `vim.notify` stubbed; return the requests made and the notifications shown.
--- Each `vim.system` call completes, from a fast event, with `result`
--- (default: curl's exit 0) unless `result` is false, which leaves it in
--- flight; its `on_exit` is kept in `stub.calls`. Calling `:wait()` on it
--- fails the check: the resume must not block the editor. So does a notify
--- or refresh from a fast event.
local function with_stubbed_rest(fn, result)
  if result == nil then
    result = { code = 0, stdout = "", stderr = "" }
  end
  local requests, notices = {}, {}
  stub.calls, stub.refreshes, stub.fast_calls = {}, 0, 0
  local saved_system, saved_refresh, saved_notify = vim.system, panel.refresh, vim.notify
  vim.system = function(args, _, on_exit)
    local method
    for index, arg in ipairs(args) do
      if arg == "--request" then
        method = args[index + 1]
      end
    end
    table.insert(requests, { method, args[#args] })
    table.insert(stub.calls, { args = args, on_exit = on_exit })
    if result then
      stub.deliver(on_exit, result)
    end
    return {
      wait = function()
        error("the resume request must not block on :wait()")
      end,
    }
  end
  panel.refresh = function()
    refuse_fast_event("refresh")
    stub.refreshes = stub.refreshes + 1
  end
  vim.notify = function(message, level)
    refuse_fast_event("vim.notify")
    table.insert(notices, { message, level })
  end
  local ok, value = pcall(function()
    local returned = fn()
    drain()
    if stub.fast_calls > 0 then
      error(("%d notify/refresh call(s) from a fast event (E5560)"):format(stub.fast_calls))
    end
    return returned
  end)
  vim.system, panel.refresh, vim.notify = saved_system, saved_refresh, saved_notify
  if not ok then
    error(value, 0)
  end
  return requests, notices, value
end

local function notified(notices, text)
  for _, notice in ipairs(notices) do
    if notice[1]:find(text, 1, true) then
      return true
    end
  end
  return false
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

check("resume does not block, shows resuming and refuses a second", function(log)
  with_task({ { id = "s-1", status = "stopped" } })
  local requests, notices = with_stubbed_rest(function()
    -- Returns with the request still in flight.
    assert_eq(panel.resume_session("task-1"), "s-1", "returns the session at once")
    assert_eq(panel.side_panel_state().focusedResuming, "s-1", "shows resuming")
    assert_eq(panel.resume_session("task-1"), nil, "a second resume is refused")
    assert_eq(stub.refreshes, 0, "no refresh before the answer")
    -- Its completion drives the message and the refresh.
    stub.deliver(stub.calls[1].on_exit, { code = 0, stdout = "", stderr = "" })
    drain()
  end, false)
  log({ requests = requests, notices = notices, refreshes = stub.refreshes })
  assert_eq(#requests, 1, "one request")
  assert_true(notified(notices, "resuming s-1…"), "resuming message")
  assert_true(notified(notices, "already resuming"), "refusal message")
  assert_true(notified(notices, "resumed session s-1"), "completion message")
  assert_eq(stub.refreshes, 1, "refreshed on completion")
  assert_eq(panel.side_panel_state().focusedResuming, nil, "no longer resuming")
end)

check("a resume timeout says it stopped waiting, not that it will happen", function(log)
  with_task({ { id = "s-1", status = "stopped" } })
  local _, notices, result = with_stubbed_rest(function()
    return panel.resume_session("task-1")
  end, { code = 28, stdout = "", stderr = "curl: (28) Operation timed out after 90000 milliseconds" })
  local max_time
  for index, arg in ipairs(stub.calls[1].args) do
    if arg == "--max-time" then
      max_time = tonumber(stub.calls[1].args[index + 1])
    end
  end
  log({ notices = notices, result = result, max_time = max_time })
  assert_true(max_time and max_time >= 60, "long --max-time")
  assert_eq(result, "s-1", "the request was sent")
  assert_true(
    notified(notices, "stopped waiting for the resume of session s-1 after 90s; the server may not have finished it; refresh to see its state"),
    "timeout message"
  )
  assert_true(not notified(notices, "requested"), "no claim that it was requested")
  assert_eq(stub.refreshes, 1, "refreshed anyway")
end)

check("a failed resume is a message, even when its body says timed out", function(log)
  with_task({ { id = "s-1", status = "stopped" } })
  local _, notices = with_stubbed_rest(function()
    return panel.resume_session("task-1")
  end, { code = 22, stdout = "upstream timed out", stderr = "curl: (22) The requested URL returned error: 500" })
  log({ notices = notices })
  assert_true(notified(notices, "could not resume session s-1"), "failure message")
  assert_true(not notified(notices, "stopped waiting"), "not read as a timeout")
  assert_eq(stub.refreshes, 1, "refreshed")
  assert_eq(rest.resume_outcome({ code = 28 }).timed_out, true, "exit 28 is a timeout")
  assert_eq(rest.resume_outcome({ code = 22, stdout = "timed out", stderr = "" }).timed_out, nil, "exit 22 is not")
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

check("resume with no daemon endpoint leaves no resume in flight", function(log)
  with_task({ { id = "s-1", status = "stopped" } })
  daemon.endpoint = nil
  local requests, notices, result = with_stubbed_rest(function()
    return panel.resume_session("task-1")
  end)
  log({ requests = requests, notices = notices, result = result })
  assert_eq(result, nil, "nothing resumed")
  assert_eq(requests, {}, "no request")
  assert_true(notified(notices, "cannot resume task task-1"), "endpoint message")
  assert_eq(panel.side_panel_state().focusedResuming, nil, "no resume in flight")
  -- Once the endpoint is known, the next resume goes through.
  daemon.endpoint = "http://127.0.0.1:9"
  local later = with_stubbed_rest(function()
    return panel.resume_session("task-1")
  end)
  assert_eq(later, { { "POST", "http://127.0.0.1:9/api/v1/sessions/s-1/resume" } }, "later resume")
end)

check("a curl killed by a signal is a failure", function(log)
  local outcome = rest.resume_outcome({ code = 0, signal = 15, stdout = "", stderr = "" })
  log(outcome)
  assert_true(outcome.ok == nil and outcome.error ~= nil, "signal 15 is not success")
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
