-- Copyright 2026 Schelling Point Labs Inc
-- SPDX-License-Identifier: AGPL-3.0-only

local models = require("agent-harbor.models")

local M = {}

M.default_timeout_ms = 2000

local function trim(value)
  return (value:gsub("^%s+", ""):gsub("%s+$", ""))
end

function M.normalize_url(url)
  if type(url) ~= "string" or trim(url) == "" then
    error("daemon URL is empty")
  end
  local normalized = trim(url)
  if not normalized:match("^[%a][%w+.-]*://") then
    normalized = "http://" .. normalized
  end
  return normalized:gsub("/+$", "")
end

function M.api_base_url(base_url)
  return M.normalize_url(base_url) .. "/api/v1"
end

local function decode_json(body)
  if type(body) ~= "string" or body == "" then
    return nil
  end
  local ok, decoded = pcall(vim.json.decode, body)
  if not ok then
    error("failed to decode daemon JSON response: " .. tostring(decoded))
  end
  return decoded
end

local function encode_json(body)
  if body == nil then
    return nil
  end
  return vim.json.encode(body)
end

local function path_escape(value)
  value = tostring(value or "")
  if type(vim.uri_encode) == "function" then
    local ok, encoded = pcall(vim.uri_encode, value, "rfc3986")
    if ok then
      return encoded
    end
    ok, encoded = pcall(vim.uri_encode, value)
    if ok then
      return encoded
    end
  end
  return (value:gsub("([^A-Za-z0-9_.~-])", function(ch)
    return string.format("%%%02X", string.byte(ch))
  end))
end

local function plenary_request(method, url, body, timeout_ms)
  local ok, curl = pcall(require, "plenary.curl")
  if not ok then
    return nil, "plenary.curl is unavailable"
  end

  local opts = {
    url = url,
    method = method,
    timeout = timeout_ms,
    headers = { ["Accept"] = "application/json" },
  }
  if body ~= nil then
    opts.body = encode_json(body)
    opts.headers["Content-Type"] = "application/json"
  end

  local response
  if type(curl.request) == "function" then
    response = curl.request(opts)
  elseif method == "GET" and type(curl.get) == "function" then
    response = curl.get(url, opts)
  elseif method == "POST" and type(curl.post) == "function" then
    response = curl.post(url, opts)
  else
    return nil, "plenary.curl does not expose a compatible request function"
  end

  local status = tonumber(response.status or response.status_code or 0)
  if status < 200 or status >= 300 then
    error(("daemon request failed for %s with HTTP %s: %s"):format(url, status, response.body or ""))
  end
  return decode_json(response.body or "")
end

local function system_request(method, url, body, timeout_ms)
  if type(vim.system) ~= "function" then
    error("vim.system is required when plenary.curl is unavailable")
  end

  local args = {
    "curl",
    "--noproxy",
    "*",
    "--fail",
    "--silent",
    "--show-error",
    "--location",
    "--max-time",
    string.format("%.3f", timeout_ms / 1000),
    "--request",
    method,
    "--header",
    "Accept: application/json",
  }
  if body ~= nil then
    vim.list_extend(args, {
      "--header",
      "Content-Type: application/json",
      "--data-binary",
      encode_json(body),
    })
  end
  table.insert(args, url)

  local result = vim.system(args, { text = true }):wait(timeout_ms + 500)
  if not result then
    error(("curl request timed out for %s"):format(url))
  end
  if result.code ~= 0 then
    error(("curl request failed for %s: %s"):format(url, result.stderr or result.stdout or result.code))
  end
  return decode_json(result.stdout or "")
end

function M.json_request(method, url, body, opts)
  opts = opts or {}
  local timeout_ms = opts.timeout_ms or M.default_timeout_ms
  local ok, result = pcall(plenary_request, method, url, body, timeout_ms)
  if ok and result ~= nil then
    return result
  end
  return system_request(method, url, body, timeout_ms)
end

function M.get_json(url, opts)
  return M.json_request("GET", url, nil, opts)
end

function M.post_json(url, body, opts)
  return M.json_request("POST", url, body or {}, opts)
end

function M.health(base_url, opts)
  local normalized = M.normalize_url(base_url)
  local candidates = {
    normalized .. "/api/v1/healthz",
    normalized .. "/api/health",
    normalized .. "/health",
  }
  local last_error
  for _, url in ipairs(candidates) do
    local ok, response = pcall(M.get_json, url, opts)
    if ok then
      return response
    end
    last_error = response
  end
  error(last_error or "daemon health probe failed")
end

function M.capabilities(base_url, opts)
  return M.get_json(M.api_base_url(base_url) .. "/platform/capabilities", opts)
end

function M.probe(base_url, opts)
  local normalized = M.normalize_url(base_url)
  return {
    baseUrl = normalized,
    apiBaseUrl = M.api_base_url(normalized),
    health = M.health(normalized, opts),
    capabilities = M.capabilities(normalized, opts),
    probedAt = os.date("!%Y-%m-%dT%H:%M:%SZ"),
  }
end

function M.list_tasks(base_url, opts)
  local response = M.get_json(M.api_base_url(base_url) .. "/tasks", opts)
  local tasks = response.tasks or {}
  return vim.tbl_map(models.task_from_json, tasks)
end

function M.list_sessions(base_url, opts)
  local response = M.get_json(M.api_base_url(base_url) .. "/sessions?perPage=100", opts)
  return response.items or {}
end

function M.task_sessions(base_url, task_id, opts)
  local response = M.get_json(M.api_base_url(base_url) .. "/tasks/" .. path_escape(task_id) .. "/sessions", opts)
  local sessions = response.sessions or {}
  return vim.tbl_map(models.task_session_from_json, sessions)
end

function M.session_history(base_url, session_id, opts)
  opts = opts or {}
  local limit = opts.limit or 200
  return M.get_json(
    M.api_base_url(base_url) .. "/sessions/" .. path_escape(session_id) .. "/events/history?limit=" .. tostring(limit),
    opts
  )
end

function M.task_diff(base_url, task_id, opts)
  return M.get_json(M.api_base_url(base_url) .. "/tasks/" .. path_escape(task_id) .. "/diff", opts)
end

function M.create_task(base_url, payload, opts)
  return M.post_json(M.api_base_url(base_url) .. "/tasks", payload, opts)
end

function M.list_feedback(base_url, task_id, opts)
  local response = M.get_json(M.api_base_url(base_url) .. "/tasks/" .. path_escape(task_id) .. "/feedback", opts)
  return response.items or {}
end

function M.respond_feedback(base_url, task_id, feedback_id, payload, opts)
  return M.post_json(
    M.api_base_url(base_url)
      .. "/tasks/"
      .. path_escape(task_id)
      .. "/feedback/"
      .. path_escape(feedback_id)
      .. "/respond",
    payload,
    opts
  )
end

function M.list_branches(base_url, opts)
  local response = M.get_json(M.api_base_url(base_url) .. "/branches", opts)
  return response.branches or {}
end

M.path_escape = path_escape

return M
