-- Copyright 2026 Schelling Point Labs Inc
-- SPDX-License-Identifier: AGPL-3.0-only
--
-- Headless checks for the Neovim task-prompt mode.
--
-- Run it only through the isolating runner:
--
--   AH_TASK_PROMPT_TEST_AH=/path/to/ah \
--     ide-plugins/nvim/tests/run-isolated.sh ide-plugins/nvim/tests/task_prompt_spec.lua
--
-- The completion checks drive the real `ah` binary from
-- AH_TASK_PROMPT_TEST_AH. Without it they skip rather than assert against a
-- stub, because a stub would not catch the thing most likely to break: the
-- wire shape between the two sides.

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
local passed, skipped = 0, 0

local function check(name, fn)
  local ok, err = pcall(fn)
  if ok then
    if err == "skip" then
      skipped = skipped + 1
      print(("skip  %s"):format(name))
    else
      passed = passed + 1
      print(("ok    %s"):format(name))
    end
  else
    table.insert(failures, ("%s: %s"):format(name, tostring(err)))
    print(("FAIL  %s: %s"):format(name, tostring(err)))
  end
end

local function assert_eq(actual, expected, message)
  if actual ~= expected then
    error(("%s: expected %s, got %s"):format(
      message or "mismatch",
      vim.inspect(expected),
      vim.inspect(actual)
    ), 2)
  end
end

local function assert_true(value, message)
  if not value then
    error(message or "expected a truthy value", 2)
  end
end

local function ah_binary()
  local binary = vim.env.AH_TASK_PROMPT_TEST_AH
  if binary == nil or binary == "" or vim.fn.executable(binary) ~= 1 then
    return nil
  end
  return binary
end

--- Create a throwaway git repository with tracked files; return its root.
local function fixture_repo()
  local root = vim.fn.tempname()
  vim.fn.mkdir(root .. "/src", "p")
  vim.fn.mkdir(root .. "/docs", "p")
  vim.fn.writefile({ "fixture" }, root .. "/src/editor.rs")
  vim.fn.writefile({ "fixture" }, root .. "/src/main.rs")
  vim.fn.writefile({ "fixture" }, root .. "/docs/readme.md")
  for _, args in ipairs({
    { "init", "--quiet" },
    { "config", "user.email", "test@example.com" },
    { "config", "user.name", "Test" },
    { "add", "-A" },
  }) do
    vim.system(vim.list_extend({ "git" }, args), { cwd = root, text = true }):wait(10000)
  end
  return root
end

--- Open a prompt buffer named `name` containing `text`, cursor at the end.
local function open_prompt(name, text)
  local dir = vim.fn.tempname()
  vim.fn.mkdir(dir, "p")
  local path = dir .. "/" .. name
  vim.cmd("enew")
  vim.cmd("edit " .. vim.fn.fnameescape(path))
  vim.api.nvim_buf_set_lines(0, 0, -1, false, { text })
  vim.api.nvim_win_set_cursor(0, { 1, #text })
  return path
end

local task_prompt = require("agent-harbor.task-prompt")

-- 1. Recognition -------------------------------------------------------------

check("recognizes ah-produced scratch file names", function()
  assert_eq(
    task_prompt.prompt_kind("/tmp/agent-harbor/ah-task-prompt-4242-aB3xY9kLmN.ahtask"),
    "task"
  )
  assert_eq(
    task_prompt.prompt_kind("/tmp/agent-harbor/ah-plan-prompt-4242-aB3xY9kLmN.ahplan"),
    "plan"
  )
  -- The dedicated subdirectory is advisory: `ah` falls back to the bare temp
  -- directory, so the basename must be enough on its own.
  assert_eq(task_prompt.prompt_kind("/tmp/ah-task-prompt-1-x.ahtask"), "task")
  assert_eq(task_prompt.prompt_kind("/var/folders/zz/T/ah-task-prompt-99-QQQ.ahtask"), "task")
end)

check("rejects near-miss names", function()
  for _, path in ipairs({
    "/tmp/notes.ahtask",
    "/tmp/plan.ahplan",
    "/tmp/ah-task-prompt-1-x.txt",
    -- Prefix and extension must agree.
    "/tmp/ah-task-prompt-1-x.ahplan",
    "/tmp/ah-plan-prompt-1-x.ahtask",
    -- No pid segment.
    "/tmp/ah-task-prompt-x.ahtask",
    "/tmp/tmpXXXXXX",
  }) do
    assert_eq(task_prompt.prompt_kind(path), nil, "should not classify " .. path)
    assert_eq(task_prompt.is_prompt_file(path), false, "should not accept " .. path)
  end
end)

check("ftdetect maps the scratch file to the task-prompt filetype", function()
  open_prompt("ah-task-prompt-1-abcdefghij.ahtask", "hello")
  assert_eq(vim.bo.filetype, "agent-harbor-task-prompt", "filetype")
  -- The ftplugin must have run too.
  assert_eq(vim.bo.commentstring, "# %s", "commentstring")
  assert_eq(
    vim.bo.omnifunc,
    "v:lua.require'agent-harbor.task-prompt'.omnifunc",
    "omnifunc"
  )
end)

check("ftdetect maps a plan prompt to the same filetype", function()
  open_prompt("ah-plan-prompt-7-abcdefghij.ahplan", "hello")
  assert_eq(vim.bo.filetype, "agent-harbor-task-prompt", "filetype")
end)

check("ftdetect leaves a user's own .ahtask file alone", function()
  open_prompt("notes.ahtask", "hello")
  assert_true(vim.bo.filetype ~= "agent-harbor-task-prompt", "should not claim notes.ahtask")
end)

-- 2. Trigger detection -------------------------------------------------------

check("detects the dashboard's triggers at token starts only", function()
  for _, case in ipairs({
    { "@edi", true },
    { "fix @src/li", true },
    { "see /etc/ho", true },
    { 'see "/etc', true },
    { "use ~/bin", true },
    { "/", true },
    -- Mid-token triggers stay literal.
    { "src/lib.rs", false },
    { "user@example.com", false },
    { "a~b", false },
    -- `@` alone needs one more character.
    { "@", false },
    -- Nothing to complete.
    { "plain prose", false },
    { "trailing space ", false },
  }) do
    local line, expected = case[1], case[2]
    assert_eq(
      task_prompt.trigger_active(line, #line),
      expected,
      ("trigger_active(%q)"):format(line)
    )
  end
end)

-- 3. Completion against the real `ah` ---------------------------------------

check("completes workspace files through ah", function()
  local binary = ah_binary()
  if binary == nil then
    return "skip"
  end
  local repo = fixture_repo()
  vim.env.AH_PROMPT_WORKSPACE = repo
  require("agent-harbor.config").setup({ mux = { ah_command = binary } })

  open_prompt("ah-task-prompt-1-abcdefghij.ahtask", "please read @editor")
  assert_eq(task_prompt.workspace(), repo, "workspace")

  local line = "please read @editor"
  local response, err = task_prompt.request(line, #line)
  assert_true(response ~= nil, "request failed: " .. tostring(err))
  assert_eq(response.trigger, "at", "trigger")
  -- The replaced span starts at the `@`, not after it.
  assert_eq(line:sub(response.tokenStart + 1, response.tokenStart + 1), "@", "tokenStart")
  assert_eq(response.tokenEnd, #line, "tokenEnd")

  local items = task_prompt.completion_items(response)
  assert_true(#items > 0, "expected candidates")
  local found = false
  for _, item in ipairs(items) do
    assert_eq(item.word:sub(1, 1), "@", "replacement must carry the sigil")
    -- `ah` has already filtered and ranked, so Vim must not re-filter.
    assert_eq(item.equal, 1, "equal")
    if item.word == "@src/editor.rs" then
      found = true
      assert_eq(item.menu, "workspace-file", "kind")
    end
  end
  assert_true(found, "expected @src/editor.rs among " .. vim.inspect(items))
  vim.env.AH_PROMPT_WORKSPACE = nil
end)

check("completes filesystem paths through ah", function()
  local binary = ah_binary()
  if binary == nil then
    return "skip"
  end
  require("agent-harbor.config").setup({ mux = { ah_command = binary } })
  local line = "look at /etc/hos"
  local response, err = task_prompt.request(line, #line)
  assert_true(response ~= nil, "request failed: " .. tostring(err))
  assert_eq(response.trigger, "slash", "trigger")
  local items = task_prompt.completion_items(response)
  local found = false
  for _, item in ipairs(items) do
    assert_eq(item.word:sub(1, 1), "/", "path replacement must be absolute")
    if item.word == "/etc/hosts" then
      found = true
    end
  end
  assert_true(found, "expected /etc/hosts among " .. vim.inspect(items))
end)

check("omnifunc reports the byte column the replacement starts at", function()
  local binary = ah_binary()
  if binary == nil then
    return "skip"
  end
  local repo = fixture_repo()
  vim.env.AH_PROMPT_WORKSPACE = repo
  require("agent-harbor.config").setup({ mux = { ah_command = binary } })

  local text = "please read @editor"
  open_prompt("ah-task-prompt-1-abcdefghij.ahtask", text)
  local start = task_prompt.omnifunc(1, "")
  assert_eq(start, 12, "omnifunc findstart")
  local items = task_prompt.omnifunc(0, "editor")
  assert_true(#items > 0, "omnifunc returned no items")
  assert_eq(items[1].word:sub(1, 1), "@", "omnifunc replacement sigil")

  -- Prose must cancel without touching the buffer.
  open_prompt("ah-task-prompt-2-abcdefghij.ahtask", "just prose")
  assert_eq(task_prompt.omnifunc(1, ""), -3, "omnifunc should cancel on prose")
  vim.env.AH_PROMPT_WORKSPACE = nil
end)

check("reports a missing binary instead of failing silently", function()
  require("agent-harbor.config").setup({
    mux = { ah_command = "agent-harbor-definitely-not-on-path" },
  })
  local response, err = task_prompt.request("read @editor", 12)
  assert_eq(response, nil, "response")
  assert_true(err ~= nil and err ~= "", "expected an error message")
end)

print(("\n%d passed, %d skipped, %d failed"):format(passed, skipped, #failures))
if #failures > 0 then
  vim.cmd("cquit 1")
end
vim.cmd("qall!")
