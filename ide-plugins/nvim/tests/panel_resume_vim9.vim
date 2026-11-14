" Copyright 2026 Schelling Point Labs Inc
" SPDX-License-Identifier: AGPL-3.0-only
"
" Vim 9 fallback checks for stopped and interrupted sessions and the resume
" action (operator decision 2026-11-12, specs/Session-Activity-States.md
" § How an execution ends, decision 5).
"
" Run it only through the isolating runner, which sets AH_VIM9_LOG:
"
"   ide-plugins/nvim/tests/run-isolated.sh ide-plugins/nvim/tests/panel_resume_vim9.vim
"
" Results go to $AH_VIM9_LOG because `vim -es` discards `:echo`. The script
" exits non-zero on failure. The fallback's REST client shells out to `curl`;
" a stub `curl` first on $PATH records each request instead, so no daemon is
" needed.

" Refuse to run outside ide-plugins/nvim/tests/run-isolated.sh, before any
" plugin code loads: HOME (and so ~/.vim, ~/.vimrc) must be inside the
" runner's isolated root, AH_IDE_TEST_ISOLATED, and no vimrc may be in use.
if empty($AH_IDE_TEST_ISOLATED) || stridx($HOME, $AH_IDE_TEST_ISOLATED . '/') != 0
      \ || !empty($MYVIMRC) || !empty($VIMINIT)
      \ || &runtimepath !~# '^' . escape($HOME, '\.~[]*^$')
  call writefile(['refusing to run: HOME=' . $HOME . ' is not inside an isolated test root'
        \ . ' (or a vimrc is in use); run this through ide-plugins/nvim/tests/run-isolated.sh'],
        \ '/dev/stderr')
  cquit 2
endif

set nocompatible
let &runtimepath = 'ide-plugins/nvim,' . &runtimepath
runtime plugin/agent_harbor.vim

let g:ah_vim9_failed = 0
" `vim -es` goes on past a failing line, so an error that skips a check would
" otherwise go unnoticed; the end of the script fails on any error message.
let v:errmsg = ''

function! s:Check(name, cond) abort
  let l:prefix = a:cond ? 'ok    ' : 'FAIL  '
  if !a:cond
    let g:ah_vim9_failed = 1
  endif
  if !empty($AH_VIM9_LOG)
    call writefile([l:prefix . a:name], $AH_VIM9_LOG, 'a')
  endif
endfunction

" A stub curl that logs its arguments, one request per line. It answers 200
" with an empty body, as the daemon's resume route does, unless the mode file
" says `timeout` (curl's --max-time firing: exit 28), `fail` (HTTP 500 whose
" body says "timed out"), `slow` (answers after a second) or `late` (a 500
" whose output outlives the process).
let s:stub_dir = tempname()
call mkdir(s:stub_dir, 'p')
let s:requests = s:stub_dir . '/requests.log'
let s:mode_file = s:stub_dir . '/mode'
call writefile(['#!/bin/sh',
      \ 'echo "$*" >> ' . shellescape(s:requests),
      \ 'mode=$(cat ' . shellescape(s:mode_file) . ' 2>/dev/null)',
      \ 'case "$mode" in',
      \ '  timeout) echo "curl: (28) Operation timed out after 90000 milliseconds" >&2; exit 28 ;;',
      \ '  fail) echo "upstream timed out"; echo "curl: (22) The requested URL returned error: 500" >&2; exit 22 ;;',
      \ '  slow) sleep 1 ;;',
      \ '  late) echo "curl: (22) HTTP 500" >&2; (sleep 0.3; echo END-OF-BODY) & exit 22 ;;',
      \ 'esac'], s:stub_dir . '/curl')
call setfperm(s:stub_dir . '/curl', 'rwxr-xr-x')
let $PATH = s:stub_dir . ':' . $PATH

function! s:Requests() abort
  return filereadable(s:requests) ? readfile(s:requests) : []
endfunction

" The resume requests among the logged ones (a refresh also probes).
function! s:ResumeRequests() abort
  return filter(s:Requests(), 'v:val =~# "/resume$"')
endfunction

function! s:CurlMode(mode) abort
  call writefile([a:mode], s:mode_file)
endfunction

" Whether the focused task's resume is still in flight.
function! s:Resuming() abort
  return agent_harbor#side_panel_state().focusedResuming isnot v:null
endfunction

" Let the resume request in flight finish (the job's exit callback runs while
" Vim sleeps), for at most five seconds.
function! s:WaitResumed() abort
  let l:deadline = reltimefloat(reltime()) + 5.0
  while s:Resuming() && reltimefloat(reltime()) < l:deadline
    sleep 20m
  endwhile
  " Let the exit callback's own refresh settle.
  sleep 20m
endfunction

" Resume through the plugin and wait for the request to finish, recording an
" error it raises as a failed check: an uncaught exception would abort this
" script before its later checks.
function! s:Resume(task_id) abort
  try
    let l:result = agent_harbor#resume_session(a:task_id)
  catch
    call s:Check('resume raised no error (' . v:exception . ')', 0)
    return v:null
  endtry
  call s:WaitResumed()
  return l:result
endfunction

let s:state = agent_harbor#_test_state()
let s:state.daemon.endpoint = 'http://127.0.0.1:9'

function! s:WithTask(sessions) abort
  let s:state.daemon.endpoint = 'http://127.0.0.1:9'
  let s:state.tasks = [{'id': 'task-1', 'status': 'pending'}]
  let s:state.task_sessions = {'task-1': a:sessions}
  let s:state.session_events = {}
  let s:state.selected_task_id = 'task-1'
  let s:state.selected_stream_session_id = v:null
endfunction

" 1. Stopped and interrupted are their own states, not failed.
for s:status in ['stopped', 'interrupted']
  call s:WithTask([{'id': 's-1', 'status': s:status}])
  let s:panel = agent_harbor#side_panel_state()
  call s:Check(s:status . ' focused status', s:panel.focusedStatus ==# s:status)
  call s:Check(s:status . ' focused resumable', s:panel.focusedResumable is v:true)
  call s:Check(s:status . ' task resumable', s:panel.tasks[0].resumable is v:true)
  call s:Check(s:status . ' has its own highlight',
        \ agent_harbor#status_highlight(s:status) ==# 'AgentHarborStatus' . toupper(s:status[0]) . s:status[1:])
  call s:Check(s:status . ' is not the failure highlight',
        \ agent_harbor#status_highlight(s:status) !=# agent_harbor#status_highlight('failed'))
  let s:lines = agent_harbor#_test_render_lines()
  call s:Check(s:status . ' row shows the word, marked resumable',
        \ index(s:lines, '* ' . s:status . ' (resumable)  task-1') >= 0)
endfor
call s:Check('failed keeps the failure highlight',
      \ agent_harbor#status_highlight('failed') ==# 'AgentHarborStatusFailed')

" 2. Resumable is exactly stopped and interrupted; an explicit flag decides.
for [s:status, s:want] in [['stopped', 1], ['interrupted', 1], ['failed', 0],
      \ ['cancelled', 0], ['completed', 0], ['running', 0]]
  call s:Check('resumable ' . s:status,
        \ agent_harbor#session_resumable({'id': 's', 'status': s:status}) == s:want)
endfor
call s:Check('explicit resumable=false is honoured',
      \ !agent_harbor#session_resumable({'id': 's', 'status': 'stopped', 'resumable': v:false}))
call s:Check('explicit resumable=true is honoured',
      \ agent_harbor#session_resumable({'id': 's', 'status': 'failed', 'resumable': v:true}))
call s:WithTask([{'id': 's-1', 'status': 'stopped', 'resumable': v:false}])
call s:Check('explicit false leaves the row unmarked',
      \ index(agent_harbor#_test_render_lines(), '* stopped  task-1') >= 0)

" 3. Resume posts for a resumable session.
call s:WithTask([{'id': 's-1', 'status': 'completed'}, {'id': 's-2', 'status': 'interrupted'}])
let s:resumed = s:Resume('task-1')
let s:sent = s:Requests()
call s:Check('resume returns the session', s:resumed ==# 's-2')
call s:Check('resume sent one request', len(s:sent) >= 1
      \ && s:sent[0] =~# '--request POST'
      \ && s:sent[0] =~# 'http://127.0.0.1:9/api/v1/sessions/s-2/resume$')
call delete(s:requests)

" 4. Resume refuses a non-resumable session, with no request.
for s:sessions in [[{'id': 's-1', 'status': 'failed'}],
      \ [{'id': 's-1', 'status': 'cancelled'}],
      \ [{'id': 's-1', 'status': 'completed'}],
      \ [{'id': 's-1', 'status': 'running'}],
      \ [{'id': 's-1', 'status': 'stopped', 'resumable': v:false}]]
  call s:WithTask(s:sessions)
  call s:Check('refuses ' . string(s:sessions[0]),
        \ s:Resume('task-1') is v:null)
endfor
call s:Check('no request for a non-resumable session', empty(s:Requests()))
call s:Check(':AgentHarborResume exists', exists(':AgentHarborResume') == 2)

" 4a. The newest resumable session is resumed whatever the list order: newest
" first in the list, so taking the LAST one resumes the old execution.
call delete(s:requests)
call s:WithTask([{'id': 's-new', 'status': 'stopped', 'started_at': '2026-11-14T12:00:00Z'},
      \ {'id': 's-old', 'status': 'interrupted', 'started_at': '2026-11-14T09:00:00Z'}])
call s:Check('newest: focused status', agent_harbor#side_panel_state().focusedStatus ==# 'stopped')
call s:Check('newest: resumes s-new', s:Resume('task-1') ==# 's-new')
call s:Check('newest: request for s-new', s:ResumeRequests() ==# []
      \ ? 0 : s:ResumeRequests()[0] =~# '/sessions/s-new/resume$')
call delete(s:requests)

" 4b. A resumable session beside a live sibling is refused.
for s:live in ['resuming', 'provisioning', 'stopping', 'pausing']
  call s:WithTask([{'id': 's-stopped', 'status': 'stopped', 'started_at': '2026-11-14T09:00:00Z'},
        \ {'id': 's-live', 'status': s:live, 'started_at': '2026-11-14T10:00:00Z'}])
  call s:Check('live ' . s:live . ': refused', s:Resume('task-1') is v:null)
  call s:Check('live ' . s:live . ': not resumable',
        \ agent_harbor#side_panel_state().focusedResumable is v:false)
endfor
call s:Check('live: no request', empty(s:ResumeRequests()))

" 4c. Failed plus stopped shows stopped (resumable); the failed one is newer
" and listed first.
call s:WithTask([{'id': 's-failed', 'status': 'failed', 'started_at': '2026-11-14T10:05:00Z'},
      \ {'id': 's-stopped', 'status': 'stopped', 'started_at': '2026-11-14T10:00:00Z'}])
call s:Check('failed+stopped: focused status', agent_harbor#side_panel_state().focusedStatus ==# 'stopped')
call s:Check('failed+stopped: row', index(agent_harbor#_test_render_lines(), '* stopped (resumable)  task-1') >= 0)

" 4d. A resume does not block: it returns with the request in flight, shows
" resuming, refuses a second resume of the task, and its completion drives the
" message and the refresh.
call delete(s:requests)
call s:CurlMode('slow')
call s:WithTask([{'id': 's-1', 'status': 'stopped'}])
let s:refreshes_before = agent_harbor#_test_refresh_count()
let s:started = reltime()
let s:resumed = agent_harbor#resume_session('task-1')
call s:Check('async: returns at once', reltimefloat(reltime(s:started)) < 0.8)
call s:Check('async: returns the session', s:resumed ==# 's-1')
call s:Check('async: shows resuming', agent_harbor#side_panel_state().focusedResuming ==# 's-1')
call s:Check('async: row shows resuming', index(agent_harbor#_test_render_lines(), '* stopped (resuming s-1…)  task-1') >= 0)
call s:Check('async: a second resume is refused', agent_harbor#resume_session('task-1') is v:null)
call s:Check('async: refusal message', execute('messages') =~# 'already resuming session s-1')
call s:Check('async: no refresh yet', agent_harbor#_test_refresh_count() == s:refreshes_before)
call s:WaitResumed()
call s:Check('async: finished', !s:Resuming())
call s:Check('async: one request', len(s:ResumeRequests()) == 1)
call s:Check('async: completion message', execute('messages') =~# 'resumed session s-1')
call s:Check('async: refreshed', agent_harbor#_test_refresh_count() > s:refreshes_before)

" 4e. A timeout (curl exit 28) says it stopped waiting, not that the resume
" will happen; a failure whose body says "timed out" is a failure.
call delete(s:requests)
call s:CurlMode('timeout')
call s:WithTask([{'id': 's-1', 'status': 'stopped'}])
call s:Check('timeout: request sent', s:Resume('task-1') ==# 's-1')
call s:Check('timeout: message', execute('messages') =~# 'stopped waiting for the resume of session s-1 after 90s; the server may not have finished it; refresh to see its state')
call s:Check('timeout: long --max-time', !empty(s:ResumeRequests())
      \ && str2float(matchstr(s:ResumeRequests()[0], '--max-time \zs[0-9.]\+')) >= 60.0)
messages clear
call s:CurlMode('fail')
call s:WithTask([{'id': 's-1', 'status': 'stopped'}])
call s:Resume('task-1')
call s:Check('failure: message', execute('messages') =~# 'could not resume session s-1')
call s:Check('failure: not read as a timeout', execute('messages') !~# 'stopped waiting')
" The error text is complete: reported once the output channel has closed,
" not when the process exits. The `late` stub exits at once and leaves a
" child holding its stdout that writes the body's last line 0.3 s later.
messages clear
call s:CurlMode('late')
call s:WithTask([{'id': 's-1', 'status': 'stopped'}])
call s:Resume('task-1')
call s:Check('failure: the whole error text', execute('messages') =~# 'END-OF-BODY')
call s:CurlMode('ok')

" 5. The rendered split panel highlights the status words in their groups.
call agent_harbor#setup({'panel': {'mode': 'split'}})
call s:WithTask([{'id': 's-1', 'status': 'stopped'}])
call agent_harbor#toggle_accordion()
call agent_harbor#toggle_accordion()
let s:panel_win = bufwinid('Agent Harbor')
let s:groups = map(getmatches(s:panel_win), 'v:val.group')
call s:Check('split panel window exists', s:panel_win > 0)
call s:Check('stopped highlight is applied', index(s:groups, 'AgentHarborStatusStopped') >= 0)
call s:Check('interrupted highlight is applied', index(s:groups, 'AgentHarborStatusInterrupted') >= 0)
let s:stopped_match = filter(getmatches(s:panel_win), 'v:val.group ==# "AgentHarborStatusStopped"')
call s:Check('stopped highlight matches the row',
      \ !empty(s:stopped_match) && '* stopped (resumable)  task-1' =~# s:stopped_match[0].pattern)
" Another plugin's match in the panel window survives a render, and ours are
" replaced, not stacked.
let s:foreign = matchadd('Search', 'Agent', 10, -1, {'window': s:panel_win})
call agent_harbor#toggle_accordion()
call agent_harbor#toggle_accordion()
let s:after = getmatches(s:panel_win)
call s:Check('a foreign match survives a render', !empty(filter(copy(s:after), 'v:val.id == s:foreign')))
call s:Check('our matches are not stacked',
      \ len(filter(copy(s:after), 'v:val.group ==# "AgentHarborStatusStopped"')) == 1)
" A window that stops showing the panel keeps none of our matches.
call win_execute(s:panel_win, 'enew')
sleep 50m
let s:left = getmatches(s:panel_win)
call s:Check('a window reused for another buffer drops our matches',
      \ empty(filter(copy(s:left), 'v:val.group =~# "^AgentHarborStatus"')))
call s:Check('and keeps the foreign one', !empty(filter(copy(s:left), 'v:val.id == s:foreign')))
call s:Check('no errors (' . v:errmsg . ')', v:errmsg ==# '')

if g:ah_vim9_failed
  cquit 1
endif
if !empty($AH_VIM9_LOG)
  call writefile(['vim9 OK'], $AH_VIM9_LOG, 'a')
endif
qall!
