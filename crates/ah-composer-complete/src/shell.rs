// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The shell builtins the `` ` `` palette offers beside the `$PATH`
//! executables, each with a one-line description.

/// POSIX and bash builtins, with what each does.
pub const BUILTINS: &[(&str, &str)] = &[
    ("alias", "define or display aliases"),
    ("bg", "resume a job in the background"),
    ("cd", "change the working directory"),
    ("command", "run a command, bypassing functions"),
    ("echo", "write arguments to standard output"),
    ("eval", "run arguments as a shell command"),
    ("exec", "replace the shell with a command"),
    ("exit", "exit the shell"),
    ("export", "set an environment variable"),
    ("fg", "resume a job in the foreground"),
    ("history", "show the command history"),
    ("jobs", "list the shell's jobs"),
    ("kill", "send a signal to a process"),
    ("printf", "write formatted output"),
    ("pwd", "print the working directory"),
    ("read", "read a line from standard input"),
    ("set", "set shell options and positional parameters"),
    ("source", "run commands from a file in this shell"),
    ("test", "evaluate a conditional expression"),
    ("type", "describe how a name would be interpreted"),
    ("ulimit", "get or set resource limits"),
    ("umask", "get or set the file mode mask"),
    ("unalias", "remove aliases"),
    ("unset", "remove a variable or function"),
    ("wait", "wait for jobs to finish"),
];

/// The description of builtin `name`, if it is one.
pub fn builtin_description(name: &str) -> Option<&'static str> {
    BUILTINS
        .iter()
        .find(|(builtin, _)| *builtin == name)
        .map(|(_, description)| *description)
}
