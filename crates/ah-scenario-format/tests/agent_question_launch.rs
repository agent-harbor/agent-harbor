// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Recorder launch eligibility at the public question-model boundary. No mocks:
//! these are the actual argv forms passed to the production pipe classifier.

mod question_launch_tests {
    use ah_scenario_format::agent_question::question_agent_from_software;

    #[test]
    fn non_interactive_launches_never_arm_question_pipe() {
        for (software, command, args) in [
            (None, "codex", vec!["exec", "fix tests"]),
            (Some("codex"), "/bin/codex", vec!["exec", "fix tests"]),
            (Some("codex"), "codex", vec!["e", "fix tests"]),
            (None, "codex", vec!["--model", "gpt", "exec", "fix tests"]),
            (
                Some("codex"),
                "ah",
                vec!["codex", "--non-interactive", "fix tests"],
            ),
            (None, "claude", vec!["-p", "fix tests"]),
            (Some("claude"), "claude", vec!["--print", "fix tests"]),
        ] {
            let args = args.into_iter().map(str::to_owned).collect::<Vec<_>>();
            assert_eq!(
                question_agent_from_software(software, command, &args),
                None,
                "{command} {args:?}"
            );
        }
    }

    #[test]
    fn interactive_launches_keep_question_pipe() {
        for (command, args) in [
            ("codex", vec!["fix tests"]),
            ("claude", vec!["fix tests"]),
            ("ah", vec!["codex", "fix tests"]),
            ("ah", vec!["codex", "exec"]),
            ("ah", vec!["codex", "e"]),
            ("ah", vec!["codex", "--cwd", "exec", "e"]),
            ("codex", vec!["--", "exec"]),
            ("codex", vec!["--model", "exec", "fix tests"]),
            ("claude", vec!["--", "-p"]),
        ] {
            let args = args.into_iter().map(str::to_owned).collect::<Vec<_>>();
            assert!(
                question_agent_from_software(None, command, &args).is_some(),
                "{command} {args:?}"
            );
        }
    }
}
