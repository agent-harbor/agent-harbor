/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

export default {
  extends: ['@commitlint/config-conventional'],
  rules: {
    // Header rules
    'header-max-length': [2, 'always', 120],

    // Type must be one of: feat, fix, refactor, ci, build, perf, update, improve, config, style, docs, test, chore
    'type-enum': [
      2,
      'always',
      [
        'feat', // New user-facing functionality or public API changes
        'fix', // Bug fixes to existing functionality
        'refactor', // Changes that improve implementation without changing functionality
        'revert', // Reverts a previous commit
        'ci', // Changes to CI/CD pipelines
        'build', // Changes to build system
        'perf', // Performance optimization without functional changes
        'update', // Change the version of a dependency
        'improve', // General improvements
        'config', // Configuration changes
        'style', // Code style changes (formatting, etc.)
        'docs', // Documentation changes
        'test', // Adding or updating tests
        'chore', // Other changes that don't modify src or test files
      ],
    ],

    // Scope is required
    // Scope can use / for sub-components (e.g., flake/inputs)
    // Scope can use glob syntax (e.g., *.ts)
    'scope-empty': [2, 'never'],
    'scope-enum': [0], // Disable enum check to allow any scope names (including / and globs)

    // Subject rules
    // Subject must:
    // - Start with a capital letter (sentence-case)
    // - Use imperative mood
    // - NOT end with a period
    // - Be concise (preferably less than 60-70 characters)
    'subject-case': [1, 'always', 'sentence-case'],
    'subject-empty': [2, 'never'],
    'subject-full-stop': [2, 'never', '.'],

    // Body and footer are optional
    // If present, body should explain why and what the change does
    // Footer must be parseable by git interpret-trailers
    'body-leading-blank': [2, 'always'],
    'body-max-line-length': [2, 'always', 500],
    'footer-leading-blank': [2, 'always'],
  },
};
