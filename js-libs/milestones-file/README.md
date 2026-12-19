# @agent-harbor/milestones-file

Org-mode milestone file parser and writer for Agent Harbor.

Milestone files (`.milestones.org`) are used to track progress on multi-milestone projects. They follow the org-mode format with specific sections for milestones, deliverables, and verification tests. The package also accepts legacy `.status.org` inputs for compatibility.

## Installation

```bash
yarn add @agent-harbor/milestones-file
```

## Requirements

Parsing runs the [`oq`](https://github.com/agent-harbor/oq) CLI as a
subprocess: `oq query` reads the Org structure and `oq validate` checks it
against `ah-lib/specs/milestones-file.schema.toml`, the schema `ah lint`
uses. The Agent Harbor development environments put `oq` on `PATH`: the Nix
dev shell (`nix develop`) on Linux and macOS, and the Reprobuild environment
of `repro.nim` (`repro exec`, the shell of the `just` recipes) on Windows.
Elsewhere, install it on `PATH`, set `AH_OQ_BIN` to the executable, or pass
`oqPath` in the parse options; `AH_OQ_BIN` and `oqPath` also override the
`oq` on `PATH`. Without any of them, parsing throws `OqNotFoundError`.
The schema is resolved through `AH_LIB_OVERLAY_DIR`, then `AH_LIB_DIR`, then
the checkout's `ah-lib/`, or taken from the `schemaPath` option.

Structural errors (no `#+TITLE`, no executable milestone section, or a missing
`* Document`/`* Introduction` unless `requireProseSections: false`) throw a
`StatusFileParseError` whose message and `ruleId` are the schema's diagnostic.

## Usage

### Parsing a Milestone File

```typescript
import { parseStatusFile, parseStatusFileFromPath } from '@agent-harbor/milestones-file';
import * as fs from 'node:fs/promises';

// Parse from string
const content = await fs.readFile('project.milestones.org', 'utf-8');
const statusFile = parseStatusFile(content);

// Or parse from path directly
const statusFile = await parseStatusFileFromPath('project.milestones.org');

console.log('Title:', statusFile.title);
console.log('Current milestone:', statusFile.document.currentMilestone);
console.log('Milestones:', statusFile.milestones.length);
```

### Working with Milestones

```typescript
import {
  getCurrentMilestone,
  getNextMilestone,
  isMilestoneReady,
  areAllDeliverablesCompleted,
  areAllTestsPassing,
} from '@agent-harbor/milestones-file';

// Get current milestone
const current = getCurrentMilestone(statusFile);
if (current) {
  console.log('Working on:', current.name);
  console.log('Status:', current.status);

  // Check progress
  console.log('Deliverables done:', areAllDeliverablesCompleted(current));
  console.log('Tests passing:', areAllTestsPassing(current));
  console.log('Ready for completion:', isMilestoneReady(current));
}

// Get next milestone
const next = getNextMilestone(statusFile);
if (next) {
  console.log('Up next:', next.name);
}
```

### Updating a Milestone File

```typescript
import {
  writeStatusFile,
  writeStatusFileToPath,
  markDeliverableCompleted,
  updateVerificationStatus,
  advanceToNextMilestone,
  addOutstandingTask,
} from '@agent-harbor/milestones-file';

// Mark a deliverable as completed (immutable updates)
let updated = markDeliverableCompleted(statusFile, 'M0', 0);

// Update a test status
updated = updateVerificationStatus(updated, 'M0', 'test_feature', 'passing');

// Add an outstanding task
updated = addOutstandingTask(updated, 'M0', 'Review code coverage');

// Advance to next milestone
const advanced = advanceToNextMilestone(updated);
if (advanced) {
  // Write back to file
  await writeStatusFileToPath('project.milestones.org', advanced);
}

// Or get the content as a string
const content = writeStatusFile(updated);
```

### Milestone File Format

```org
#+TITLE: Project Status

* Document
  :PROPERTIES:
  :next_steps: Implement feature X
  :last_updated: 2026-01-20
  :current_milestone: M1
  :END:

* Introduction
  :PROPERTIES:
  :initiative_goals: Build a scalable API
  :related_specs: [[file:specs/api.md][API Spec]]
  :END:

  This project implements a REST API for...

* Milestones

** M0: Initial Setup
   :PROPERTIES:
   :status: completed
   :END:

*** Deliverables
    - [x] Create project structure
    - [x] Add configuration

*** Verification
    - test_name: test_setup
      file: tests/setup.test.ts
      description: Verifies initial setup
      status: passing

** M1: Core Features
   :PROPERTIES:
   :status: in_progress
   :END:

*** Deliverables
    - [x] Implement data model
    - [ ] Add API endpoints

*** Verification
    - test_name: test_data_model
      file: tests/model.test.ts
      description: Tests data model
      status: passing

    - test_name: test_api_endpoints
      description: Tests API endpoints
      status: pending

*** Implementation Details
    Using TypeScript with strict mode enabled.

*** Key Source Files
    - src/model.ts - Data model definitions
    - src/api.ts - API route handlers

*** Outstanding Tasks
    - [ ] Add input validation
    - [ ] Add rate limiting

* References
  - [[file:docs/architecture.md][Architecture Doc]]
```

## API Reference

### Parser Functions

| Function                                 | Description                         |
| ---------------------------------------- | ----------------------------------- |
| `parseStatusFile(content)`               | Parse milestone file from string    |
| `parseStatusFileFromPath(path)`          | Parse milestone file from file path |
| `getCurrentMilestone(file)`              | Get the current milestone           |
| `getNextMilestone(file)`                 | Get the next milestone              |
| `areAllDeliverablesCompleted(milestone)` | Check if all deliverables are done  |
| `areAllTestsPassing(milestone)`          | Check if all tests pass             |
| `isMilestoneReady(milestone)`            | Check if milestone can be completed |

### Writer Functions

| Function                                            | Description                 |
| --------------------------------------------------- | --------------------------- |
| `writeStatusFile(file)`                             | Convert to org-mode string  |
| `writeStatusFileToPath(path, file)`                 | Write to file               |
| `updateDocumentProperties(file, props)`             | Update document section     |
| `updateLastUpdated(file)`                           | Update to today's date      |
| `updateMilestone(file, id, props)`                  | Update milestone properties |
| `markDeliverableCompleted(file, mid, idx)`          | Mark deliverable done       |
| `updateVerificationStatus(file, mid, name, status)` | Update test status          |
| `advanceToNextMilestone(file)`                      | Move to next milestone      |
| `addOutstandingTask(file, mid, task)`               | Add a task                  |
| `removeOutstandingTask(file, mid, idx)`             | Remove a task               |
| `addKeySourceFile(file, mid, entry)`                | Add source file entry       |
| `updateImplementationDetails(file, mid, details)`   | Set implementation details  |
| `appendImplementationDetails(file, mid, details)`   | Append to details           |
| `addDeliverable(file, mid, description)`            | Add new deliverable         |
| `addVerificationEntry(file, mid, entry)`            | Add new test                |

### Types

```typescript
interface StatusFile {
  title: string;
  document: {
    nextSteps: string;
    lastUpdated: string;
    currentMilestone: string;
  };
  introduction: {
    initiativeGoals: string;
    relatedSpecs: string[];
    content: string;
  };
  milestones: Milestone[];
  references?: string[];
}

interface Milestone {
  id: string;
  name: string;
  status: 'planned' | 'in_progress' | 'completed' | 'blocked';
  deliverables: Deliverable[];
  verification: VerificationEntry[];
  implementationDetails: string;
  keySourceFiles: SourceFileEntry[];
  outstandingTasks: string[];
}

interface Deliverable {
  description: string;
  completed: boolean;
}

interface VerificationEntry {
  testName: string;
  description: string;
  status: 'pending' | 'passing' | 'failing';
  file?: string;
}

interface SourceFileEntry {
  path: string;
  description: string;
}
```

## License

AGPL-3.0-only
