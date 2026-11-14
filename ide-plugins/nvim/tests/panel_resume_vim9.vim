" Copyright 2026 Schelling Point Labs Inc
" SPDX-License-Identifier: AGPL-3.0-only
"
" Vim 9 fallback checks for stopped and interrupted sessions and the resume
" action (operator decision 2026-11-12, specs/Session-Activity-States.md
" § How an execution ends, decision 5).
"
" Run with:
"
"   AH_VIM9_LOG=/tmp/vim9-resume.log \
"     vim -es -u NONE -S ide-plugins/nvim/tests/panel_resume_vim9.vim
"
" Results go to $AH_VIM9_LOG because `vim -es` discards `:echo`. The script
" exits non-zero on failure. The fallback's REST client shells out to `curl`;
" a stub `curl` first on $PATH records each request instead, so no daemon is
" needed.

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

" A stub curl that logs its arguments, one request per line, and answers 200
" with an empty body, as the daemon's resume route does.
let s:stub_dir = tempname()
call mkdir(s:stub_dir, 'p')
let s:requests = s:stub_dir . '/requests.log'
call writefile(['#!/bin/sh', 'echo "$*" >> ' . shellescape(s:requests)], s:stub_dir . '/curl')
call setfperm(s:stub_dir . '/curl', 'rwxr-xr-x')
let $PATH = s:stub_dir . ':' . $PATH

function! s:Requests() abort
  return filereadable(s:requests) ? readfile(s:requests) : []
endfunction

let s:state = agent_harbor#_test_state()
let s:state.daemon.endpoint = 'http://127.0.0.1:9'

function! s:WithTask(sessions) abort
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
let s:resumed = agent_harbor#resume_session('task-1')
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
        \ agent_harbor#resume_session('task-1') is v:null)
endfor
call s:Check('no request for a non-resumable session', empty(s:Requests()))
call s:Check(':AgentHarborResume exists', exists(':AgentHarborResume') == 2)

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
call s:Check('no errors (' . v:errmsg . ')', v:errmsg ==# '')

if g:ah_vim9_failed
  cquit 1
endif
if !empty($AH_VIM9_LOG)
  call writefile(['vim9 OK'], $AH_VIM9_LOG, 'a')
endif
qall!
