" Copyright 2026 Schelling Point Labs Inc
" SPDX-License-Identifier: AGPL-3.0-only
"
" Vim 9 fallback checks for the task-prompt mode.
"
" The Vim 9 host has no `vim.system`, so it gets the synchronous `omnifunc`
" path only. These checks prove that path works, which the Neovim spec cannot:
" `ftplugin/agent-harbor-task-prompt.vim` bails out under Neovim by design.
"
" Run with:
"
"   AH_VIM9_LOG=/tmp/vim9.log \
"   AH_TASK_PROMPT_TEST_AH=/path/to/ah \
"     vim -es -u NONE -S ide-plugins/nvim/tests/task_prompt_vim9.vim
"
" Results go to $AH_VIM9_LOG because `vim -es` discards `:echo`. The script
" exits non-zero on failure.

set nocompatible
let &runtimepath = 'ide-plugins/nvim,' . &runtimepath
filetype plugin on

let g:ah_vim9_failed = 0

function! s:Check(name, cond) abort
  let l:prefix = a:cond ? 'ok    ' : 'FAIL  '
  if !a:cond
    let g:ah_vim9_failed = 1
  endif
  if !empty($AH_VIM9_LOG)
    call writefile([l:prefix . a:name], $AH_VIM9_LOG, 'a')
  endif
endfunction

" 1. Trigger detection -- the dashboard's rules, at token starts only.
call s:Check('trigger @edi', agent_harbor#task_prompt_trigger_active('@edi', 4))
call s:Check('trigger /etc', agent_harbor#task_prompt_trigger_active('see /etc/ho', 11))
call s:Check('trigger ~/bin', agent_harbor#task_prompt_trigger_active('use ~/bin', 9))
call s:Check('no trigger src/lib.rs',
      \ !agent_harbor#task_prompt_trigger_active('src/lib.rs', 10))
call s:Check('no trigger user@example.com',
      \ !agent_harbor#task_prompt_trigger_active('user@example.com', 16))
call s:Check('no trigger prose',
      \ !agent_harbor#task_prompt_trigger_active('plain prose', 11))
call s:Check('no trigger bare @', !agent_harbor#task_prompt_trigger_active('@', 1))

" 2. ftdetect and ftplugin wiring.
let s:dir = tempname()
call mkdir(s:dir, 'p')
execute 'edit' fnameescape(s:dir . '/ah-task-prompt-1-abcdefghij.ahtask')
call s:Check('filetype', &filetype ==# 'agent-harbor-task-prompt')
call s:Check('omnifunc', &omnifunc ==# 'agent_harbor#task_prompt_omnifunc')
call s:Check('commentstring', &commentstring ==# '# %s')

execute 'edit' fnameescape(s:dir . '/notes.ahtask')
call s:Check('a user''s own .ahtask file is left alone',
      \ &filetype !=# 'agent-harbor-task-prompt')

" 3. omnifunc against the real `ah`.
if !empty($AH_TASK_PROMPT_TEST_AH) && executable($AH_TASK_PROMPT_TEST_AH)
  execute 'edit' fnameescape(s:dir . '/ah-task-prompt-2-abcdefghij.ahtask')
  call setline(1, 'look at /etc/hos')
  normal! 1G$
  " findstart must return the byte column of the `/`, not of the needle.
  call s:Check('omnifunc findstart is the trigger column',
        \ agent_harbor#task_prompt_omnifunc(1, '') == 8)
  let s:items = agent_harbor#task_prompt_omnifunc(0, 'etc/hos')
  call s:Check('omnifunc returned items', len(s:items) > 0)
  call s:Check('omnifunc found /etc/hosts',
        \ index(map(copy(s:items), 'v:val.word'), '/etc/hosts') >= 0)
  " `ah` has already filtered and ranked; Vim must not re-filter.
  call s:Check('omnifunc items are not refiltered', s:items[0].equal == 1)

  call setline(1, 'just prose')
  normal! 1G$
  call s:Check('omnifunc cancels on prose',
        \ agent_harbor#task_prompt_omnifunc(1, '') == -3)
elseif !empty($AH_VIM9_LOG)
  call writefile(['skip  omnifunc (AH_TASK_PROMPT_TEST_AH unset)'], $AH_VIM9_LOG, 'a')
endif

if g:ah_vim9_failed
  cquit 1
endif
if !empty($AH_VIM9_LOG)
  call writefile(['vim9 OK'], $AH_VIM9_LOG, 'a')
endif
qall!
