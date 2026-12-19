---- MODULE AgentSessionSupervision ----
EXTENDS Naturals, FiniteSets

\* Executable abstraction for Agent-Session-Supervision.md §§2, 4, 7, 8,
\* and 12. Parent and fork-child obligations are represented by the same map:
\* after adoption, neither is hidden inside the continuation operation. The
\* operation and its source/target assignments remain separate durable facts.

CONSTANTS
    Supervisors,
    Executions,
    MaxEpoch,
    MaxFailures,
    UnsafeExitCompletes,
    EnforceFencing,
    EnforceIntentBeforeCreate,
    EnforceTerminalBeforeCleanup,
    EnforceInitiatorAuthorization,
    EnforceUniqueChild,
    PreserveParentOnFork,
    EnforceAssignmentRetirementProof,
    EnforceExtantExecutionCleanup,
    EnforceTargetIntentBeforeFence,
    EnforceTargetVerification,
    EnableChildRecovery,
    EnableTargetCleanup

None == "none"
Parent == "parent"
Child == "child"
Source == "source"
Target == "target"
Obligations == {Parent, Child}
Assignments == {Source, Target}
Epochs == 0..MaxEpoch

VARIABLES
    obligations,
    executionState,
    executionEpoch,
    executionObligation,
    executionAssignment,
    assignments,
    operation,
    networkUp,
    nodesUp,
    failuresLeft,
    unauthorizedOutputAccepted,
    forkChangedParent

\* forkChangedParent is a history variable. Only the continuation steps of a
\* fork set it, by comparing the parent's frame before and after the step, so
\* an environment action on the parent (suspension, an authorized terminal
\* request, a crash) never sets it. allVars are the system's variables, over
\* which fairness is stated; specVars add the history variable for the step
\* subscripts of the specifications.

allVars ==
    <<obligations, executionState, executionEpoch, executionObligation,
      executionAssignment, assignments, operation, networkUp, nodesUp,
      failuresLeft, unauthorizedOutputAccepted>>

specVars == <<allVars, forkChangedParent>>

FirstSupervisor == CHOOSE supervisor \in Supervisors : TRUE
FirstExecution == CHOOSE execution \in Executions : TRUE
SecondExecution ==
    CHOOSE execution \in Executions \ {FirstExecution} : TRUE

AbsentObligation ==
    [exists |-> FALSE,
     status |-> "open",
     desired |-> "progressing",
     pendingTerminalEvidence |-> None,
     terminalEvidence |-> None,
     resourceIntent |-> FALSE,
     resourcePresent |-> FALSE,
     resourceReleased |-> FALSE,
     cleanupIntent |-> FALSE,
     prerequisiteApproved |-> FALSE,
     prerequisiteState |-> "idle",
     prerequisiteReady |-> FALSE,
     leaseOwner |-> None,
     currentEpoch |-> 0]

EmptyParent ==
    [exists |-> TRUE,
     status |-> "open",
     desired |-> "progressing",
     pendingTerminalEvidence |-> None,
     terminalEvidence |-> None,
     resourceIntent |-> FALSE,
     resourcePresent |-> FALSE,
     resourceReleased |-> FALSE,
     cleanupIntent |-> FALSE,
     prerequisiteApproved |-> FALSE,
     prerequisiteState |-> "idle",
     prerequisiteReady |-> FALSE,
     leaseOwner |-> None,
     currentEpoch |-> 0]

ReadyObligation ==
    [exists |-> TRUE,
     status |-> "open",
     desired |-> "progressing",
     pendingTerminalEvidence |-> None,
     terminalEvidence |-> None,
     resourceIntent |-> TRUE,
     resourcePresent |-> TRUE,
     resourceReleased |-> FALSE,
     cleanupIntent |-> FALSE,
     prerequisiteApproved |-> TRUE,
     prerequisiteState |-> "succeeded",
     prerequisiteReady |-> TRUE,
     leaseOwner |-> FirstSupervisor,
     currentEpoch |-> 1]

TerminalObligation(resourceIsPresent) ==
    [exists |-> TRUE,
     status |-> "terminal",
     desired |-> "terminal",
     pendingTerminalEvidence |-> None,
     terminalEvidence |-> "completion",
     resourceIntent |-> resourceIsPresent,
     resourcePresent |-> resourceIsPresent,
     resourceReleased |-> ~resourceIsPresent,
     cleanupIntent |-> TRUE,
     prerequisiteApproved |-> TRUE,
     prerequisiteState |-> "succeeded",
     prerequisiteReady |-> TRUE,
     leaseOwner |-> None,
     currentEpoch |-> 1]

AbsentAssignment ==
    [state |-> "absent",
     obligation |-> None,
     resourcesPresent |-> FALSE,
     absenceConfirmed |-> FALSE]

SourceAssignment(resourcesArePresent) ==
    [state |-> "adopted",
     obligation |-> Parent,
     resourcesPresent |-> resourcesArePresent,
     absenceConfirmed |-> FALSE]

EmptyOperation ==
    [kind |-> None,
     state |-> None,
     initiator |-> None,
     requestedExpansion |-> FALSE,
     checkpointDurable |-> FALSE,
     sourceExecution |-> None,
     sourceEpoch |-> 0,
     sourcePrepared |-> FALSE,
     targetVerified |-> FALSE,
     targetAdopted |-> FALSE,
     childCreations |-> 0]

RunningExecutions(obligation) ==
    {execution \in Executions :
        executionState[execution] = "running"
        /\ executionObligation[execution] = obligation}

ExecutionIsExtant(execution) ==
    executionState[execution] \in {"running", "fenced"}

ExtantExecutions(obligation) ==
    {execution \in Executions :
        ExecutionIsExtant(execution)
        /\ executionObligation[execution] = obligation}

CanPublish(execution) ==
    LET obligation == executionObligation[execution] IN
    LET assignment == executionAssignment[execution] IN
        /\ executionState[execution] = "running"
        /\ obligation \in Obligations
        /\ assignment \in Assignments
        /\ obligations[obligation].exists
        /\ obligations[obligation].status = "open"
        /\ assignments[assignment].state = "adopted"
        /\ assignments[assignment].obligation = obligation
        /\ executionEpoch[execution] = obligations[obligation].currentEpoch
        /\ networkUp
        /\ obligations[obligation].leaseOwner # None
        /\ obligations[obligation].leaseOwner \in nodesUp

AuthoritativeExecutions(obligation) ==
    {execution \in Executions :
        executionObligation[execution] = obligation /\ CanPublish(execution)}

AssignmentExecutions(assignment) ==
    {execution \in Executions :
        executionAssignment[execution] = assignment
        /\ executionState[execution] = "running"}

AssignmentExtantExecutions(assignment) ==
    {execution \in Executions :
        executionAssignment[execution] = assignment
        /\ ExecutionIsExtant(execution)}

InitiatorIsAuthorized ==
    operation.initiator # "agent" \/ ~operation.requestedExpansion

OperationBlocksOrdinaryLaunch(obligation) ==
    /\ operation.state \notin {None, "requested", "committed"}
    /\ operation.kind \in {"profile_transition", "fork"}
    /\ obligation \in Obligations

TypeOK ==
    /\ obligations \in
        [Obligations ->
          [exists: BOOLEAN,
           status: {"open", "terminal"},
           desired: {"progressing", "awaiting_input", "suspended", "terminal"},
           pendingTerminalEvidence: {None, "completion", "authorized"},
           terminalEvidence: {None, "completion", "authorized"},
           resourceIntent: BOOLEAN,
           resourcePresent: BOOLEAN,
           resourceReleased: BOOLEAN,
           cleanupIntent: BOOLEAN,
           prerequisiteApproved: BOOLEAN,
           prerequisiteState: {"idle", "running", "succeeded"},
           prerequisiteReady: BOOLEAN,
           leaseOwner: Supervisors \cup {None},
           currentEpoch: Epochs]]
    /\ executionState \in [Executions -> {"absent", "running", "fenced"}]
    /\ executionEpoch \in [Executions -> Epochs]
    /\ executionObligation \in [Executions -> Obligations \cup {None}]
    /\ executionAssignment \in [Executions -> Assignments \cup {None}]
    /\ assignments \in
        [Assignments ->
          [state: {"absent", "intent", "allocated", "verified", "adopted",
                   "release_pending", "retired"},
           obligation: Obligations \cup {None},
           resourcesPresent: BOOLEAN,
           absenceConfirmed: BOOLEAN]]
    /\ operation \in
        [kind: {None, "profile_transition", "fork"},
         state: {None, "requested", "admitted", "target_intent",
                 "checkpointed", "source_prepared", "target_allocated",
                 "target_verified", "committed"},
         initiator: {None, "developer", "agent", "manager", "policy"},
         requestedExpansion: BOOLEAN,
         checkpointDurable: BOOLEAN,
         sourceExecution: Executions \cup {None},
         sourceEpoch: Epochs,
         sourcePrepared: BOOLEAN,
         targetVerified: BOOLEAN,
         targetAdopted: BOOLEAN,
         childCreations: 0..2]
    /\ networkUp \in BOOLEAN
    /\ nodesUp \subseteq Supervisors
    /\ failuresLeft \in 0..MaxFailures
    /\ unauthorizedOutputAccepted \in BOOLEAN
    /\ forkChangedParent \in BOOLEAN

Init ==
    /\ obligations = [o \in Obligations |->
          IF o = Parent THEN EmptyParent ELSE AbsentObligation]
    /\ executionState = [execution \in Executions |-> "absent"]
    /\ executionEpoch = [execution \in Executions |-> 0]
    /\ executionObligation = [execution \in Executions |-> None]
    /\ executionAssignment = [execution \in Executions |-> None]
    /\ assignments = [assignment \in Assignments |->
          IF assignment = Source THEN SourceAssignment(FALSE)
          ELSE AbsentAssignment]
    /\ operation = EmptyOperation
    /\ networkUp = TRUE
    /\ nodesUp = Supervisors
    /\ failuresLeft = MaxFailures
    /\ unauthorizedOutputAccepted = FALSE
    /\ forkChangedParent = FALSE

ReadyRuntimeInit ==
    /\ obligations = [o \in Obligations |->
          IF o = Parent THEN ReadyObligation ELSE AbsentObligation]
    /\ executionState = [execution \in Executions |->
          IF execution = FirstExecution THEN "running" ELSE "absent"]
    /\ executionEpoch = [execution \in Executions |->
          IF execution = FirstExecution THEN 1 ELSE 0]
    /\ executionObligation = [execution \in Executions |->
          IF execution = FirstExecution THEN Parent ELSE None]
    /\ executionAssignment = [execution \in Executions |->
          IF execution = FirstExecution THEN Source ELSE None]
    /\ assignments = [assignment \in Assignments |->
          IF assignment = Source THEN SourceAssignment(TRUE)
          ELSE AbsentAssignment]
    /\ networkUp = TRUE
    /\ nodesUp = Supervisors
    /\ failuresLeft = MaxFailures
    /\ unauthorizedOutputAccepted = FALSE
    /\ forkChangedParent = FALSE

RecoveryInit ==
    /\ ReadyRuntimeInit
    /\ operation = EmptyOperation

ContinuationInit ==
    /\ ReadyRuntimeInit
    /\ \E kind \in {"profile_transition", "fork"} :
         operation =
           [EmptyOperation EXCEPT
             !.kind = kind,
             !.state = "admitted",
             !.initiator = "developer",
             !.sourceExecution = FirstExecution,
             !.sourceEpoch = 1]

PostForkCrashedInit ==
    /\ obligations = [o \in Obligations |-> ReadyObligation]
    /\ executionState = [execution \in Executions |-> "absent"]
    /\ executionEpoch = [execution \in Executions |-> 1]
    /\ executionObligation = [execution \in Executions |-> None]
    /\ executionAssignment = [execution \in Executions |-> None]
    /\ assignments = [assignment \in Assignments |->
          IF assignment = Source
          THEN SourceAssignment(TRUE)
          ELSE [state |-> "adopted", obligation |-> Child,
                resourcesPresent |-> TRUE, absenceConfirmed |-> FALSE]]
    /\ operation =
        [kind |-> "fork", state |-> "committed", initiator |-> "developer",
         requestedExpansion |-> FALSE, checkpointDurable |-> TRUE,
         sourceExecution |-> FirstExecution, sourceEpoch |-> 1,
         sourcePrepared |-> FALSE, targetVerified |-> TRUE,
         targetAdopted |-> TRUE, childCreations |-> 1]
    /\ networkUp = TRUE
    /\ nodesUp = Supervisors
    /\ failuresLeft = 0
    /\ unauthorizedOutputAccepted = FALSE
    /\ forkChangedParent = FALSE

PostForkTerminalInit ==
    \* Both independently terminal obligations begin with executor and branch
    \* resources present and with one fenced-but-physically-extant execution
    \* each. Cleanup must first retire those executions, then confirm assignment
    \* absence, retire both assignments, and finally release both obligations.
    /\ obligations = [obligation \in Obligations |-> TerminalObligation(TRUE)]
    /\ executionState = [execution \in Executions |->
          IF execution \in {FirstExecution, SecondExecution}
          THEN "fenced" ELSE "absent"]
    /\ executionEpoch = [execution \in Executions |-> 1]
    /\ executionObligation = [execution \in Executions |->
          IF execution = FirstExecution THEN Parent
          ELSE IF execution = SecondExecution THEN Child ELSE None]
    /\ executionAssignment = [execution \in Executions |->
          IF execution = FirstExecution THEN Source
          ELSE IF execution = SecondExecution THEN Target ELSE None]
    /\ assignments = [assignment \in Assignments |->
          IF assignment = Source
          THEN [state |-> "adopted", obligation |-> Parent,
                resourcesPresent |-> TRUE, absenceConfirmed |-> FALSE]
          ELSE [state |-> "adopted", obligation |-> Child,
                resourcesPresent |-> TRUE, absenceConfirmed |-> FALSE]]
    /\ operation =
        [kind |-> "fork", state |-> "committed", initiator |-> "developer",
         requestedExpansion |-> FALSE, checkpointDurable |-> TRUE,
         sourceExecution |-> FirstExecution, sourceEpoch |-> 1,
         sourcePrepared |-> FALSE, targetVerified |-> TRUE,
         targetAdopted |-> TRUE, childCreations |-> 1]
    /\ networkUp = TRUE
    /\ nodesUp = Supervisors
    /\ failuresLeft = 0
    /\ unauthorizedOutputAccepted = FALSE
    /\ forkChangedParent = FALSE

CommitResourceIntent(obligation) ==
    /\ obligations[obligation].exists
    /\ obligations[obligation].status = "open"
    /\ ~obligations[obligation].resourceIntent
    /\ obligations' =
        [obligations EXCEPT ![obligation].resourceIntent = TRUE]
    /\ UNCHANGED <<executionState, executionEpoch, executionObligation,
                    executionAssignment, assignments, operation, networkUp,
                    nodesUp, failuresLeft, unauthorizedOutputAccepted>>

CreateResource(obligation) ==
    /\ obligations[obligation].exists
    /\ obligations[obligation].status = "open"
    /\ ~obligations[obligation].resourcePresent
    /\ ~obligations[obligation].resourceReleased
    /\ (obligations[obligation].resourceIntent \/ ~EnforceIntentBeforeCreate)
    /\ networkUp
    /\ obligations' =
        [obligations EXCEPT ![obligation].resourcePresent = TRUE]
    /\ UNCHANGED <<executionState, executionEpoch, executionObligation,
                    executionAssignment, assignments, operation, networkUp,
                    nodesUp, failuresLeft, unauthorizedOutputAccepted>>

ApprovePrerequisite(obligation) ==
    \* This is an authenticated human/policy environment event. It is
    \* intentionally absent from every fairness formula below.
    /\ obligations[obligation].exists
    /\ obligations[obligation].resourcePresent
    /\ ~obligations[obligation].prerequisiteApproved
    /\ obligations' =
        [obligations EXCEPT ![obligation].prerequisiteApproved = TRUE]
    /\ UNCHANGED <<executionState, executionEpoch, executionObligation,
                    executionAssignment, assignments, operation, networkUp,
                    nodesUp, failuresLeft, unauthorizedOutputAccepted>>

StartPrerequisite(obligation) ==
    /\ obligations[obligation].exists
    /\ obligations[obligation].status = "open"
    /\ obligations[obligation].resourcePresent
    /\ obligations[obligation].prerequisiteApproved
    /\ obligations[obligation].prerequisiteState = "idle"
    /\ networkUp
    /\ obligations' =
        [obligations EXCEPT ![obligation].prerequisiteState = "running"]
    /\ UNCHANGED <<executionState, executionEpoch, executionObligation,
                    executionAssignment, assignments, operation, networkUp,
                    nodesUp, failuresLeft, unauthorizedOutputAccepted>>

FinishPrerequisite(obligation) ==
    /\ obligations[obligation].exists
    /\ obligations[obligation].status = "open"
    /\ obligations[obligation].prerequisiteState = "running"
    /\ networkUp
    /\ obligations' =
        [obligations EXCEPT
          ![obligation].prerequisiteState = "succeeded",
          ![obligation].prerequisiteReady = TRUE]
    /\ UNCHANGED <<executionState, executionEpoch, executionObligation,
                    executionAssignment, assignments, operation, networkUp,
                    nodesUp, failuresLeft, unauthorizedOutputAccepted>>

TakeLease(obligation, supervisor) ==
    /\ obligations[obligation].exists
    /\ obligations[obligation].status = "open"
    /\ obligations[obligation].desired = "progressing"
    /\ ~(obligation = Parent
         /\ operation.kind = "fork"
         /\ operation.state \notin {None, "requested", "committed"})
    /\ AuthoritativeExecutions(obligation) = {}
    /\ networkUp
    /\ supervisor \in nodesUp
    /\ obligations[obligation].leaseOwner = None
    /\ obligations[obligation].currentEpoch < MaxEpoch
    /\ obligations' =
        [obligations EXCEPT
          ![obligation].leaseOwner = supervisor,
          ![obligation].currentEpoch = @ + 1]
    /\ UNCHANGED <<executionState, executionEpoch, executionObligation,
                    executionAssignment, assignments, operation, networkUp,
                    nodesUp, failuresLeft, unauthorizedOutputAccepted>>

ExpireLease(obligation) ==
    /\ obligations[obligation].exists
    /\ obligations[obligation].leaseOwner # None
    /\ (~networkUp \/ obligations[obligation].leaseOwner \notin nodesUp)
    /\ obligations' =
        [obligations EXCEPT ![obligation].leaseOwner = None]
    /\ UNCHANGED <<executionState, executionEpoch, executionObligation,
                    executionAssignment, assignments, operation, networkUp,
                    nodesUp, failuresLeft, unauthorizedOutputAccepted>>

Launch(obligation, execution, assignment) ==
    /\ obligations[obligation].exists
    /\ obligations[obligation].status = "open"
    /\ obligations[obligation].desired = "progressing"
    /\ ~OperationBlocksOrdinaryLaunch(obligation)
    /\ (obligation # Child \/ EnableChildRecovery)
    /\ obligations[obligation].resourcePresent
    /\ obligations[obligation].prerequisiteApproved
    /\ obligations[obligation].prerequisiteState = "succeeded"
    /\ obligations[obligation].prerequisiteReady
    /\ networkUp
    /\ obligations[obligation].leaseOwner # None
    /\ obligations[obligation].leaseOwner \in nodesUp
    /\ AuthoritativeExecutions(obligation) = {}
    \* §4 step 6: a replacement launches only after every earlier execution of
    \* the obligation is stopped and confirmed gone, not merely made
    \* non-authoritative by a newer epoch.
    /\ ExtantExecutions(obligation) = {}
    /\ executionState[execution] = "absent"
    /\ assignments[assignment].state = "adopted"
    /\ assignments[assignment].obligation = obligation
    /\ executionState' =
        [executionState EXCEPT ![execution] = "running"]
    /\ executionEpoch' =
        [executionEpoch EXCEPT ![execution] = obligations[obligation].currentEpoch]
    /\ executionObligation' =
        [executionObligation EXCEPT ![execution] = obligation]
    /\ executionAssignment' =
        [executionAssignment EXCEPT ![execution] = assignment]
    /\ assignments' =
        [assignments EXCEPT ![assignment].resourcesPresent = TRUE]
    /\ UNCHANGED <<obligations, operation, networkUp, nodesUp, failuresLeft,
                    unauthorizedOutputAccepted>>

FenceStale(execution) ==
    /\ executionState[execution] = "running"
    /\ executionObligation[execution] \in Obligations
    /\ executionEpoch[execution]
         # obligations[executionObligation[execution]].currentEpoch
    /\ executionState' = [executionState EXCEPT ![execution] = "fenced"]
    /\ UNCHANGED <<obligations, executionEpoch, executionObligation,
                    executionAssignment, assignments, operation, networkUp,
                    nodesUp, failuresLeft, unauthorizedOutputAccepted>>

RetireFencedExecution(execution) ==
    /\ executionState[execution] = "fenced"
    /\ executionState' = [executionState EXCEPT ![execution] = "absent"]
    /\ executionObligation' = [executionObligation EXCEPT ![execution] = None]
    /\ executionAssignment' = [executionAssignment EXCEPT ![execution] = None]
    /\ UNCHANGED <<obligations, executionEpoch, assignments, operation,
                    networkUp, nodesUp, failuresLeft,
                    unauthorizedOutputAccepted>>

AttemptPublish(execution) ==
    /\ executionState[execution] = "running"
    /\ ~CanPublish(execution)
    /\ unauthorizedOutputAccepted' =
          IF EnforceFencing THEN unauthorizedOutputAccepted ELSE TRUE
    /\ UNCHANGED <<obligations, executionState, executionEpoch,
                    executionObligation, executionAssignment, assignments,
                    operation, networkUp, nodesUp, failuresLeft>>

MakeCompletionProofAvailable(obligation, execution) ==
    \* External/provider evidence arrival: AH cannot schedule this action and
    \* no fairness assumption below requires an agent to finish.
    /\ operation.state \in {None, "committed"}
    /\ execution \in AuthoritativeExecutions(obligation)
    /\ obligations' =
        [obligations EXCEPT
          ![obligation].desired = "terminal",
          ![obligation].pendingTerminalEvidence = "completion"]
    /\ UNCHANGED <<executionState, executionEpoch, executionObligation,
                    executionAssignment, assignments, operation, networkUp,
                    nodesUp, failuresLeft, unauthorizedOutputAccepted>>

RequestAuthorizedTerminal(obligation) ==
    \* Authenticated human/policy input is another external event. It is
    \* deliberately present in CoreNext but absent from OperationalCoreNext.
    /\ operation.state \in {None, "committed"}
    /\ obligations[obligation].exists
    /\ obligations[obligation].status = "open"
    /\ obligations[obligation].desired # "terminal"
    /\ obligations' =
        [obligations EXCEPT
          ![obligation].desired = "terminal",
          ![obligation].pendingTerminalEvidence = "authorized"]
    /\ UNCHANGED <<executionState, executionEpoch, executionObligation,
                    executionAssignment, assignments, operation, networkUp,
                    nodesUp, failuresLeft, unauthorizedOutputAccepted>>

SetAwaitingInput(obligation) ==
    /\ obligations[obligation].exists
    /\ obligations[obligation].status = "open"
    /\ obligations[obligation].desired = "progressing"
    /\ obligations' =
        [obligations EXCEPT ![obligation].desired = "awaiting_input"]
    /\ UNCHANGED <<executionState, executionEpoch, executionObligation,
                    executionAssignment, assignments, operation, networkUp,
                    nodesUp, failuresLeft, unauthorizedOutputAccepted>>

Suspend(obligation) ==
    /\ obligations[obligation].exists
    /\ obligations[obligation].status = "open"
    /\ obligations[obligation].desired \in {"progressing", "awaiting_input"}
    /\ obligations' =
        [obligations EXCEPT ![obligation].desired = "suspended"]
    /\ UNCHANGED <<executionState, executionEpoch, executionObligation,
                    executionAssignment, assignments, operation, networkUp,
                    nodesUp, failuresLeft, unauthorizedOutputAccepted>>

ResumeProgress(obligation) ==
    /\ obligations[obligation].exists
    /\ obligations[obligation].status = "open"
    /\ obligations[obligation].desired \in {"awaiting_input", "suspended"}
    /\ obligations' =
        [obligations EXCEPT ![obligation].desired = "progressing"]
    /\ UNCHANGED <<executionState, executionEpoch, executionObligation,
                    executionAssignment, assignments, operation, networkUp,
                    nodesUp, failuresLeft, unauthorizedOutputAccepted>>

FenceForTerminal(obligation, execution) ==
    /\ obligations[obligation].status = "open"
    /\ obligations[obligation].desired = "terminal"
    /\ obligations[obligation].pendingTerminalEvidence # None
    /\ executionObligation[execution] = obligation
    /\ executionState[execution] = "running"
    /\ executionState' = [executionState EXCEPT ![execution] = "fenced"]
    /\ UNCHANGED <<obligations, executionEpoch, executionObligation,
                    executionAssignment, assignments, operation, networkUp,
                    nodesUp, failuresLeft, unauthorizedOutputAccepted>>

ConfirmTerminal(obligation) ==
    \* This is the AH-owned confirmation step. Once valid external evidence is
    \* durable and every publisher is fenced, weak fairness may apply to it.
    \* Fenced executions remain physically extant; confirmation records only
    \* terminal non-authority and does not assert process/resource absence.
    /\ obligations[obligation].exists
    /\ obligations[obligation].status = "open"
    /\ obligations[obligation].desired = "terminal"
    /\ obligations[obligation].pendingTerminalEvidence # None
    /\ RunningExecutions(obligation) = {}
    /\ LET acceptedEvidence == obligations[obligation].pendingTerminalEvidence IN
       obligations' =
         [obligations EXCEPT
           ![obligation].status = "terminal",
           ![obligation].terminalEvidence = acceptedEvidence,
           ![obligation].pendingTerminalEvidence = None,
           ![obligation].cleanupIntent = TRUE,
           ![obligation].leaseOwner = None]
    /\ UNCHANGED <<executionState, executionEpoch, executionObligation,
                    executionAssignment, assignments, operation, networkUp,
                    nodesUp, failuresLeft, unauthorizedOutputAccepted>>

CrashExecution(execution) ==
    /\ executionState[execution] = "running"
    /\ executionObligation[execution] \in Obligations
    /\ failuresLeft > 0
    /\ LET obligation == executionObligation[execution] IN
       obligations' =
         [obligations EXCEPT
           ![obligation].status =
               IF UnsafeExitCompletes THEN "terminal" ELSE @,
           ![obligation].desired =
               IF UnsafeExitCompletes THEN "terminal" ELSE @,
           ![obligation].cleanupIntent =
               IF UnsafeExitCompletes THEN TRUE ELSE @,
           ![obligation].leaseOwner = None]
    /\ executionState' = [executionState EXCEPT ![execution] = "absent"]
    /\ executionObligation' = [executionObligation EXCEPT ![execution] = None]
    /\ executionAssignment' = [executionAssignment EXCEPT ![execution] = None]
    /\ failuresLeft' = failuresLeft - 1
    /\ UNCHANGED <<executionEpoch, assignments, operation, networkUp, nodesUp,
                    unauthorizedOutputAccepted>>

CrashSupervisor(supervisor) ==
    /\ supervisor \in nodesUp
    /\ failuresLeft > 0
    /\ nodesUp' = nodesUp \ {supervisor}
    /\ failuresLeft' = failuresLeft - 1
    /\ UNCHANGED <<obligations, executionState, executionEpoch,
                    executionObligation, executionAssignment, assignments,
                    operation, networkUp, unauthorizedOutputAccepted>>

RestartSupervisor(supervisor) ==
    /\ supervisor \notin nodesUp
    /\ nodesUp' = nodesUp \cup {supervisor}
    /\ UNCHANGED <<obligations, executionState, executionEpoch,
                    executionObligation, executionAssignment, assignments,
                    operation, networkUp, failuresLeft,
                    unauthorizedOutputAccepted>>

Partition ==
    /\ networkUp
    /\ failuresLeft > 0
    /\ networkUp' = FALSE
    /\ failuresLeft' = failuresLeft - 1
    /\ UNCHANGED <<obligations, executionState, executionEpoch,
                    executionObligation, executionAssignment, assignments,
                    operation, nodesUp, unauthorizedOutputAccepted>>

HealPartition ==
    /\ ~networkUp
    /\ networkUp' = TRUE
    /\ UNCHANGED <<obligations, executionState, executionEpoch,
                    executionObligation, executionAssignment, assignments,
                    operation, nodesUp, failuresLeft,
                    unauthorizedOutputAccepted>>

RebootHost ==
    /\ failuresLeft > 0
    /\ (nodesUp # {} \/ networkUp
        \/ \E execution \in Executions : executionState[execution] = "running")
    /\ obligations' = [o \in Obligations |->
          IF obligations[o].exists /\ obligations[o].status = "open"
          THEN [obligations[o] EXCEPT
                  !.leaseOwner = None,
                  !.prerequisiteState = "idle",
                  !.prerequisiteReady = FALSE]
          ELSE obligations[o]]
    /\ nodesUp' = {}
    /\ networkUp' = FALSE
    /\ executionState' = [execution \in Executions |-> "absent"]
    /\ executionObligation' = [execution \in Executions |-> None]
    /\ executionAssignment' = [execution \in Executions |-> None]
    /\ failuresLeft' = failuresLeft - 1
    /\ UNCHANGED <<executionEpoch, assignments, operation,
                    unauthorizedOutputAccepted>>

BeginAssignmentRelease(assignment) ==
    /\ assignments[assignment].state = "adopted"
    /\ assignments[assignment].obligation \in Obligations
    /\ obligations[assignments[assignment].obligation].status = "terminal"
    \* Persisting release intent is safe while a terminal execution is fenced,
    \* but absence confirmation and retirement below wait for physical absence.
    /\ RunningExecutions(assignments[assignment].obligation) = {}
    /\ assignments' =
        [assignments EXCEPT ![assignment].state = "release_pending"]
    /\ UNCHANGED <<obligations, executionState, executionEpoch,
                    executionObligation, executionAssignment, operation,
                    networkUp, nodesUp, failuresLeft,
                    unauthorizedOutputAccepted>>

ConfirmAssignmentAbsent(assignment) ==
    /\ assignments[assignment].state = "release_pending"
    /\ assignments[assignment].resourcesPresent
    /\ (AssignmentExtantExecutions(assignment) = {}
        \/ (~EnforceExtantExecutionCleanup
            /\ AssignmentExecutions(assignment) = {}))
    /\ (assignment # Target \/ EnableTargetCleanup)
    /\ assignments' =
        [assignments EXCEPT
          ![assignment].resourcesPresent = FALSE,
          ![assignment].absenceConfirmed = TRUE]
    /\ UNCHANGED <<obligations, executionState, executionEpoch,
                    executionObligation, executionAssignment, operation,
                    networkUp, nodesUp, failuresLeft,
                    unauthorizedOutputAccepted>>

RetireAssignment(assignment) ==
    /\ assignments[assignment].state = "release_pending"
    /\ (AssignmentExtantExecutions(assignment) = {}
        \/ ~EnforceExtantExecutionCleanup)
    /\ ((~assignments[assignment].resourcesPresent
         /\ assignments[assignment].absenceConfirmed)
        \/ ~EnforceAssignmentRetirementProof)
    /\ assignments' =
        [assignments EXCEPT ![assignment].state = "retired"]
    /\ UNCHANGED <<obligations, executionState, executionEpoch,
                    executionObligation, executionAssignment, operation,
                    networkUp, nodesUp, failuresLeft,
                    unauthorizedOutputAccepted>>

CleanupResource(obligation) ==
    /\ obligations[obligation].exists
    /\ obligations[obligation].resourcePresent
    /\ (ExtantExecutions(obligation) = {}
        \/ (~EnforceExtantExecutionCleanup
            /\ RunningExecutions(obligation) = {}))
    /\ networkUp
    /\ ((obligations[obligation].status = "terminal"
         /\ obligations[obligation].cleanupIntent
         /\ \A assignment \in Assignments :
              assignments[assignment].obligation = obligation
              => assignments[assignment].state = "retired"
                  /\ ~assignments[assignment].resourcesPresent)
        \/ ~EnforceTerminalBeforeCleanup)
    /\ obligations' =
        [obligations EXCEPT
          ![obligation].resourcePresent = FALSE,
          ![obligation].resourceIntent = FALSE,
          ![obligation].resourceReleased = TRUE]
    /\ UNCHANGED <<executionState, executionEpoch, executionObligation,
                    executionAssignment, assignments, operation, networkUp,
                    nodesUp, failuresLeft, unauthorizedOutputAccepted>>

CoreStep ==
    \/ \E obligation \in Obligations : CommitResourceIntent(obligation)
    \/ \E obligation \in Obligations : CreateResource(obligation)
    \/ \E obligation \in Obligations : ApprovePrerequisite(obligation)
    \/ \E obligation \in Obligations : StartPrerequisite(obligation)
    \/ \E obligation \in Obligations : FinishPrerequisite(obligation)
    \/ \E obligation \in Obligations, supervisor \in Supervisors :
          TakeLease(obligation, supervisor)
    \/ \E obligation \in Obligations : ExpireLease(obligation)
    \/ \E obligation \in Obligations, execution \in Executions,
          assignment \in Assignments : Launch(obligation, execution, assignment)
    \/ \E execution \in Executions : FenceStale(execution)
    \/ \E execution \in Executions : RetireFencedExecution(execution)
    \/ \E execution \in Executions : AttemptPublish(execution)
    \/ (\E obligation \in Obligations, execution \in Executions :
          MakeCompletionProofAvailable(obligation, execution))
    \/ (\E obligation \in Obligations : RequestAuthorizedTerminal(obligation))
    \/ \E obligation \in Obligations : SetAwaitingInput(obligation)
    \/ \E obligation \in Obligations : Suspend(obligation)
    \/ \E obligation \in Obligations : ResumeProgress(obligation)
    \/ \E obligation \in Obligations, execution \in Executions :
          FenceForTerminal(obligation, execution)
    \/ \E obligation \in Obligations : ConfirmTerminal(obligation)
    \/ \E execution \in Executions : CrashExecution(execution)
    \/ \E supervisor \in Supervisors : CrashSupervisor(supervisor)
    \/ \E supervisor \in Supervisors : RestartSupervisor(supervisor)
    \/ Partition
    \/ HealPartition
    \/ RebootHost
    \/ \E assignment \in Assignments : BeginAssignmentRelease(assignment)
    \/ \E assignment \in Assignments : ConfirmAssignmentAbsent(assignment)
    \/ \E assignment \in Assignments : RetireAssignment(assignment)
    \/ \E obligation \in Obligations : CleanupResource(obligation)

OperationalCoreStep ==
    \* Approval, completion-proof arrival, authorized terminal requests, and
    \* other desired-state changes are external choices, not supervisor
    \* progress. Liveness initial states already contain approval.
    \/ \E obligation \in Obligations : StartPrerequisite(obligation)
    \/ \E obligation \in Obligations : FinishPrerequisite(obligation)
    \/ \E obligation \in Obligations, supervisor \in Supervisors :
          TakeLease(obligation, supervisor)
    \/ \E obligation \in Obligations : ExpireLease(obligation)
    \/ \E obligation \in Obligations, execution \in Executions,
          assignment \in Assignments : Launch(obligation, execution, assignment)
    \/ \E execution \in Executions : FenceStale(execution)
    \/ \E execution \in Executions : RetireFencedExecution(execution)
    \/ \E execution \in Executions : AttemptPublish(execution)
    \/ \E obligation \in Obligations, execution \in Executions :
          FenceForTerminal(obligation, execution)
    \/ \E obligation \in Obligations : ConfirmTerminal(obligation)
    \/ \E execution \in Executions : CrashExecution(execution)
    \/ \E supervisor \in Supervisors : CrashSupervisor(supervisor)
    \/ \E supervisor \in Supervisors : RestartSupervisor(supervisor)
    \/ Partition
    \/ HealPartition
    \/ RebootHost
    \/ \E assignment \in Assignments : BeginAssignmentRelease(assignment)
    \/ \E assignment \in Assignments : ConfirmAssignmentAbsent(assignment)
    \/ \E assignment \in Assignments : RetireAssignment(assignment)
    \/ \E obligation \in Obligations : CleanupResource(obligation)

\* Core steps are supervisor progress and environment events; they never set
\* the fork's history variable.
CoreNext == CoreStep /\ UNCHANGED forkChangedParent
OperationalCoreNext == OperationalCoreStep /\ UNCHANGED forkChangedParent

RequestContinuation(kind, actor, expands, source) ==
    /\ operation.kind = None
    /\ obligations[Parent].status = "open"
    /\ obligations[Parent].desired = "progressing"
    /\ source \in AuthoritativeExecutions(Parent)
    /\ kind \in {"profile_transition", "fork"}
    /\ actor \in {"developer", "agent", "manager", "policy"}
    /\ expands \in BOOLEAN
    /\ assignments[Target].state = "absent"
    /\ operation' =
        [operation EXCEPT
          !.kind = kind,
          !.state = "requested",
          !.initiator = actor,
          !.requestedExpansion = expands,
          !.sourceExecution = source,
          !.sourceEpoch = executionEpoch[source]]
    /\ UNCHANGED <<obligations, executionState, executionEpoch,
                    executionObligation, executionAssignment, assignments,
                    networkUp, nodesUp, failuresLeft,
                    unauthorizedOutputAccepted>>

AdmitContinuation ==
    /\ operation.state = "requested"
    /\ (InitiatorIsAuthorized \/ ~EnforceInitiatorAuthorization)
    /\ operation.sourceEpoch = obligations[Parent].currentEpoch
    /\ operation.sourceExecution \in AuthoritativeExecutions(Parent)
    /\ operation' = [operation EXCEPT !.state = "admitted"]
    /\ UNCHANGED <<obligations, executionState, executionEpoch,
                    executionObligation, executionAssignment, assignments,
                    networkUp, nodesUp, failuresLeft,
                    unauthorizedOutputAccepted>>

CommitTargetIntent ==
    /\ operation.state = "admitted"
    /\ assignments[Target].state = "absent"
    /\ LET targetObligation ==
          IF operation.kind = "fork" THEN Child ELSE Parent
       IN
       /\ assignments' =
            [assignments EXCEPT
              ![Target] =
                [state |-> "intent", obligation |-> targetObligation,
                 resourcesPresent |-> FALSE, absenceConfirmed |-> FALSE]]
       /\ obligations' =
            IF operation.kind = "fork"
            THEN [obligations EXCEPT
                    ![Child] =
                      [ReadyObligation EXCEPT
                        !.currentEpoch = obligations[Parent].currentEpoch]]
            ELSE obligations
    /\ operation' =
        [operation EXCEPT
          !.state = "target_intent",
          !.childCreations =
              IF operation.kind = "fork" THEN 1 ELSE @]
    /\ UNCHANGED <<executionState, executionEpoch, executionObligation,
                    executionAssignment, networkUp, nodesUp, failuresLeft,
                    unauthorizedOutputAccepted>>

DuplicateChildCreation ==
    /\ operation.kind = "fork"
    /\ operation.state = "target_intent"
    /\ ~EnforceUniqueChild
    /\ operation.childCreations = 1
    /\ operation' = [operation EXCEPT !.childCreations = 2]
    /\ UNCHANGED <<obligations, executionState, executionEpoch,
                    executionObligation, executionAssignment, assignments,
                    networkUp, nodesUp, failuresLeft,
                    unauthorizedOutputAccepted>>

CommitCheckpoint ==
    /\ operation.state = "target_intent"
    /\ assignments[Target].state = "intent"
    /\ operation' =
        [operation EXCEPT
          !.state =
              IF operation.kind = "fork"
              THEN "source_prepared"
              ELSE "checkpointed",
          !.checkpointDurable = TRUE]
    /\ UNCHANGED <<obligations, executionState, executionEpoch,
                    executionObligation, executionAssignment, assignments,
                    networkUp, nodesUp, failuresLeft,
                    unauthorizedOutputAccepted>>

PrepareSource ==
    /\ operation.state = "checkpointed"
    /\ operation.kind = "profile_transition"
    /\ operation.checkpointDurable
    /\ assignments[Target].state = "intent"
    /\ operation.sourceExecution \in Executions
    /\ obligations[Parent].currentEpoch < MaxEpoch
    /\ executionState' =
         IF EnforceFencing
            /\ ExecutionIsExtant(operation.sourceExecution)
         THEN [executionState EXCEPT
                ![operation.sourceExecution] = "fenced"]
         ELSE executionState
    /\ obligations' =
         IF EnforceFencing
         THEN [obligations EXCEPT
                ![Parent].currentEpoch = @ + 1]
         ELSE obligations
    /\ assignments' =
         [assignments EXCEPT ![Source].state = "release_pending"]
    /\ operation' =
        [operation EXCEPT
          !.state = "source_prepared",
          !.sourcePrepared = EnforceFencing]
    /\ UNCHANGED <<executionEpoch, executionObligation,
                    executionAssignment, networkUp, nodesUp, failuresLeft,
                    unauthorizedOutputAccepted>>

UnsafePrepareSourceBeforeIntent ==
    /\ operation.state = "admitted"
    /\ operation.kind = "profile_transition"
    /\ ~EnforceTargetIntentBeforeFence
    /\ operation.sourceExecution \in Executions
    /\ obligations[Parent].currentEpoch < MaxEpoch
    /\ executionState' =
        IF ExecutionIsExtant(operation.sourceExecution)
        THEN [executionState EXCEPT ![operation.sourceExecution] = "fenced"]
        ELSE executionState
    /\ obligations' =
        [obligations EXCEPT ![Parent].currentEpoch = @ + 1]
    /\ assignments' =
        [assignments EXCEPT ![Source].state = "release_pending"]
    /\ operation' =
        [operation EXCEPT
          !.state = "source_prepared",
          !.sourcePrepared = TRUE]
    /\ UNCHANGED <<executionEpoch, executionObligation,
                    executionAssignment, networkUp, nodesUp, failuresLeft,
                    unauthorizedOutputAccepted>>

AllocateTarget(candidate) ==
    /\ operation.state \in {"source_prepared", "target_allocated",
                              "target_verified"}
    /\ assignments[Target].state \in {"intent", "allocated", "verified"}
    /\ candidate \in Executions
    /\ executionState[candidate] = "absent"
    /\ LET targetObligation == assignments[Target].obligation IN
       /\ targetObligation \in Obligations
       /\ obligations[targetObligation].exists
       /\ obligations[targetObligation].status = "open"
       /\ obligations[targetObligation].resourceIntent
       /\ obligations[targetObligation].resourcePresent
       /\ obligations[targetObligation].prerequisiteApproved
       /\ obligations[targetObligation].prerequisiteState = "succeeded"
       /\ obligations[targetObligation].prerequisiteReady
       /\ obligations[targetObligation].leaseOwner # None
       /\ obligations[targetObligation].leaseOwner \in nodesUp
       /\ networkUp
       /\ (RunningExecutions(targetObligation) = {}
           \/ (operation.kind = "profile_transition" /\ ~EnforceFencing))
       /\ executionEpoch' =
            [executionEpoch EXCEPT
              ![candidate] = obligations[targetObligation].currentEpoch]
       /\ executionObligation' =
            [executionObligation EXCEPT ![candidate] = targetObligation]
    /\ (operation.kind # "profile_transition"
        \/ operation.sourcePrepared
        \/ ~EnforceFencing)
    /\ executionState' = [executionState EXCEPT ![candidate] = "running"]
    /\ executionAssignment' =
        [executionAssignment EXCEPT ![candidate] = Target]
    /\ assignments' =
        [assignments EXCEPT
          ![Target].state = "allocated",
          ![Target].resourcesPresent = TRUE]
    /\ operation' =
        [operation EXCEPT
          !.state = "target_allocated",
          !.targetVerified = FALSE]
    /\ UNCHANGED <<obligations, networkUp, nodesUp, failuresLeft,
                    unauthorizedOutputAccepted>>

VerifyTarget ==
    /\ operation.state = "target_allocated"
    /\ assignments[Target].state = "allocated"
    /\ AssignmentExecutions(Target) # {}
    /\ assignments' = [assignments EXCEPT ![Target].state = "verified"]
    /\ operation' =
        [operation EXCEPT
          !.state = "target_verified",
          !.targetVerified = TRUE]
    /\ UNCHANGED <<obligations, executionState, executionEpoch,
                    executionObligation, executionAssignment, networkUp,
                    nodesUp, failuresLeft, unauthorizedOutputAccepted>>

CommitContinuation ==
    /\ operation.state = "target_verified"
    /\ operation.targetVerified
    /\ assignments[Target].state = "verified"
    /\ assignments' = [assignments EXCEPT ![Target].state = "adopted"]
    /\ obligations' =
        IF operation.kind = "fork" /\ ~PreserveParentOnFork
        THEN [obligations EXCEPT
               ![Parent].status = "terminal",
               ![Parent].desired = "terminal",
               ![Parent].terminalEvidence = "authorized",
               ![Parent].cleanupIntent = TRUE]
        ELSE obligations
    /\ operation' =
        [operation EXCEPT
          !.state = "committed",
          !.targetAdopted = TRUE]
    /\ UNCHANGED <<executionState, executionEpoch, executionObligation,
                    executionAssignment, networkUp, nodesUp, failuresLeft,
                    unauthorizedOutputAccepted>>

UnsafeCommitUnverifiedTarget ==
    /\ operation.state = "target_allocated"
    /\ ~EnforceTargetVerification
    /\ assignments[Target].state = "allocated"
    /\ assignments' = [assignments EXCEPT ![Target].state = "adopted"]
    /\ operation' =
        [operation EXCEPT
          !.state = "committed",
          !.targetAdopted = TRUE]
    /\ UNCHANGED <<obligations, executionState, executionEpoch,
                    executionObligation, executionAssignment, networkUp,
                    nodesUp, failuresLeft, unauthorizedOutputAccepted>>

ContinuationStep ==
    \/ \E kind \in {"profile_transition", "fork"},
          actor \in {"developer", "agent", "manager", "policy"},
          expands \in BOOLEAN, source \in Executions :
          RequestContinuation(kind, actor, expands, source)
    \/ AdmitContinuation
    \/ CommitTargetIntent
    \/ DuplicateChildCreation
    \/ CommitCheckpoint
    \/ PrepareSource
    \/ UnsafePrepareSourceBeforeIntent
    \/ \E candidate \in Executions : AllocateTarget(candidate)
    \/ VerifyTarget
    \/ CommitContinuation
    \/ UnsafeCommitUnverifiedTarget

\* What a fork must leave alone: the parent obligation, the parent's extant
\* executions (state, epoch, assignment) and the source assignment. An absent
\* execution identity the parent once used may be reused for the child.
ParentFrame ==
    <<obligations[Parent],
      assignments[Source],
      [execution \in Executions |->
          IF executionObligation[execution] = Parent
             /\ ExecutionIsExtant(execution)
          THEN <<executionState[execution], executionEpoch[execution],
                 executionAssignment[execution]>>
          ELSE None]>>

OperationNext ==
    /\ ContinuationStep
    /\ forkChangedParent' =
          (forkChangedParent
           \/ (operation'.kind = "fork" /\ ParentFrame' # ParentFrame))

Next == CoreNext \/ OperationNext
OperationalNext == OperationalCoreNext \/ OperationNext
CombinedNext ==
    OperationalNext
    \/ /\ \/ \E completionObligation \in Obligations, execution \in Executions :
                MakeCompletionProofAvailable(completionObligation, execution)
          \/ \E terminalObligation \in Obligations :
                RequestAuthorizedTerminal(terminalObligation)
       /\ UNCHANGED forkChangedParent
OperationalCoreNextWithoutHealing ==
    OperationalCoreNext /\ ~HealPartition
OperationalNextWithoutHealing ==
    OperationalNext /\ ~HealPartition

OperationalFairness ==
    /\ \A obligation \in Obligations : WF_allVars(StartPrerequisite(obligation))
    /\ \A obligation \in Obligations : WF_allVars(FinishPrerequisite(obligation))
    /\ \A obligation \in Obligations : WF_allVars(ExpireLease(obligation))
    /\ WF_allVars(HealPartition)
    /\ \A supervisor \in Supervisors :
          WF_allVars(RestartSupervisor(supervisor))
    /\ \A obligation \in Obligations, supervisor \in Supervisors :
          SF_allVars(TakeLease(obligation, supervisor))
    /\ \A obligation \in Obligations, execution \in Executions,
          assignment \in Assignments :
          WF_allVars(Launch(obligation, execution, assignment))
    /\ \A execution \in Executions : WF_allVars(FenceStale(execution))
    /\ \A execution \in Executions : WF_allVars(RetireFencedExecution(execution))
    /\ \A obligation \in Obligations, execution \in Executions :
          WF_allVars(FenceForTerminal(obligation, execution))
    /\ \A obligation \in Obligations : WF_allVars(ConfirmTerminal(obligation))
    /\ \A assignment \in Assignments :
          WF_allVars(BeginAssignmentRelease(assignment))
    /\ \A assignment \in Assignments :
          WF_allVars(ConfirmAssignmentAbsent(assignment))
    /\ \A assignment \in Assignments :
          WF_allVars(RetireAssignment(assignment))
    /\ \A obligation \in Obligations : WF_allVars(CleanupResource(obligation))

OperationalFairnessWithoutHealing ==
    /\ \A obligation \in Obligations : WF_allVars(StartPrerequisite(obligation))
    /\ \A obligation \in Obligations : WF_allVars(FinishPrerequisite(obligation))
    /\ \A obligation \in Obligations : WF_allVars(ExpireLease(obligation))
    /\ \A supervisor \in Supervisors :
          WF_allVars(RestartSupervisor(supervisor))
    /\ \A obligation \in Obligations, supervisor \in Supervisors :
          SF_allVars(TakeLease(obligation, supervisor))
    /\ \A obligation \in Obligations, execution \in Executions,
          assignment \in Assignments :
          WF_allVars(Launch(obligation, execution, assignment))
    /\ \A execution \in Executions : WF_allVars(FenceStale(execution))
    /\ \A execution \in Executions : WF_allVars(RetireFencedExecution(execution))
    /\ \A obligation \in Obligations, execution \in Executions :
          WF_allVars(FenceForTerminal(obligation, execution))
    /\ \A obligation \in Obligations : WF_allVars(ConfirmTerminal(obligation))
    /\ \A assignment \in Assignments :
          WF_allVars(BeginAssignmentRelease(assignment))
    /\ \A assignment \in Assignments :
          WF_allVars(ConfirmAssignmentAbsent(assignment))
    /\ \A assignment \in Assignments :
          WF_allVars(RetireAssignment(assignment))
    /\ \A obligation \in Obligations : WF_allVars(CleanupResource(obligation))

OperationFairness ==
    /\ WF_allVars(CommitTargetIntent)
    /\ WF_allVars(CommitCheckpoint)
    /\ WF_allVars(PrepareSource)
    /\ \A execution \in Executions : WF_allVars(AllocateTarget(execution))
    /\ WF_allVars(VerifyTarget)
    /\ WF_allVars(CommitContinuation)

SafetySpec == Init /\ [][Next]_specVars
RecoverySpec ==
    RecoveryInit /\ [][OperationalCoreNext]_specVars /\ OperationalFairness
ContinuationSpec ==
    ContinuationInit /\ [][OperationalNext]_specVars
    /\ OperationalFairness /\ OperationFairness
CombinedFairSpec ==
    ContinuationInit /\ [][CombinedNext]_specVars
    /\ OperationalFairness /\ OperationFairness
RecoverySpecWithoutHealing ==
    RecoveryInit /\ [][OperationalCoreNextWithoutHealing]_specVars
    /\ OperationalFairnessWithoutHealing
PostForkRecoverySpec ==
    PostForkCrashedInit /\ [][OperationalNext]_specVars /\ OperationalFairness
PostForkCleanupSpec ==
    PostForkTerminalInit /\ [][OperationalNext]_specVars /\ OperationalFairness

NoFalseCompletion ==
    \A obligation \in Obligations :
      obligations[obligation].status = "terminal"
      => obligations[obligation].terminalEvidence # None

NoResourceWithoutIntent ==
    \A obligation \in Obligations :
      obligations[obligation].resourcePresent
      => obligations[obligation].resourceIntent

NoPrematureRelease ==
    \A obligation \in Obligations :
      obligations[obligation].resourceReleased
      => obligations[obligation].status = "terminal"

AtMostOneAuthoritativeExecution ==
    \A obligation \in Obligations :
      Cardinality(AuthoritativeExecutions(obligation)) <= 1

NoReplacementWhilePriorExecutionRuns ==
    \A obligation \in Obligations :
      Cardinality(RunningExecutions(obligation)) <= 1

NoUnauthorizedOutputAccepted == ~unauthorizedOutputAccepted

PrerequisitesGateExecution ==
    \A obligation \in Obligations :
      AuthoritativeExecutions(obligation) # {}
      => obligations[obligation].prerequisiteApproved
          /\ obligations[obligation].prerequisiteState = "succeeded"
          /\ obligations[obligation].prerequisiteReady

OpenObligationOwnsResourceIntent ==
    \A obligation \in Obligations :
      (obligations[obligation].exists
       /\ obligations[obligation].status = "open"
       /\ obligations[obligation].resourcePresent)
      => obligations[obligation].resourceIntent

ResourceAbsenceHasNoExecution ==
    \A obligation \in Obligations :
      (obligations[obligation].exists
       /\ ~obligations[obligation].resourcePresent)
      => ExtantExecutions(obligation) = {}

EveryExecutionHasExistingObligation ==
    \A execution \in Executions :
      ExecutionIsExtant(execution)
      => executionObligation[execution] \in Obligations
          /\ obligations[executionObligation[execution]].exists

NoUnauthorizedContinuation ==
    operation.state \notin {None, "requested"} => InitiatorIsAuthorized

ForkCreatesAtMostOneChild ==
    operation.kind = "fork" => operation.childCreations <= 1

ForkChildIntentBeforeAllocation ==
    (operation.kind = "fork"
     /\ assignments[Target].state
          \in {"allocated", "verified", "adopted", "release_pending", "retired"})
    => obligations[Child].exists
        /\ (obligations[Child].resourceIntent
            \/ obligations[Child].resourceReleased)
        /\ assignments[Target].obligation = Child

ForkPreservesParent == ~forkChangedParent

ForkDoesNotFenceParent ==
    (operation.kind = "fork"
     /\ operation.state \in {"target_intent", "source_prepared",
                               "target_allocated", "target_verified"})
    => ~operation.sourcePrepared
        /\ obligations[Parent].currentEpoch = operation.sourceEpoch
        /\ assignments[Source].state = "adopted"
        /\ assignments[Source].obligation = Parent

TargetIntentBeforeSourcePreparation ==
    operation.sourcePrepared => assignments[Target].state # "absent"

ContinuationIntentBeforeAllocation ==
    assignments[Target].state
      \in {"allocated", "verified", "adopted", "release_pending", "retired"}
    => operation.checkpointDurable
        /\ assignments[Target].obligation \in Obligations
        /\ (obligations[assignments[Target].obligation].resourceIntent
            \/ obligations[assignments[Target].obligation].resourceReleased)

ProfileTransitionFencesSource ==
    (operation.kind = "profile_transition"
     /\ assignments[Target].state
          \in {"allocated", "verified", "adopted", "release_pending", "retired"})
    => operation.sourcePrepared
        /\ operation.sourceExecution \in Executions
        /\ AssignmentExecutions(Source) = {}
        /\ operation.sourceEpoch < obligations[Parent].currentEpoch

TargetVerifiedBeforeAdoption ==
    assignments[Target].state = "adopted"
    => operation.state = "committed"
        /\ operation.targetVerified
        /\ operation.targetAdopted

NoPrematureAssignmentRetirement ==
    \A assignment \in Assignments :
      assignments[assignment].state = "retired"
      => assignments[assignment].absenceConfirmed
          /\ ~assignments[assignment].resourcesPresent

RetiredAssignmentIsAbsent ==
    \A assignment \in Assignments :
      assignments[assignment].state = "retired"
      => AssignmentExtantExecutions(assignment) = {}

ConfirmedAssignmentAbsenceHasNoExtantExecution ==
    \A assignment \in Assignments :
      assignments[assignment].absenceConfirmed
      => AssignmentExtantExecutions(assignment) = {}

ContinuitySatisfied(obligation) ==
    AuthoritativeExecutions(obligation) # {}
    \/ obligations[obligation].desired # "progressing"
    \/ obligations[obligation].status = "terminal"

ObligationClean(obligation) ==
    /\ obligations[obligation].status = "terminal"
    /\ ~obligations[obligation].resourcePresent
    /\ \A assignment \in Assignments :
         assignments[assignment].obligation = obligation
         => assignments[assignment].state = "retired"
             /\ ~assignments[assignment].resourcesPresent

TerminalCleanupPending(obligation) ==
    /\ obligations[obligation].exists
    /\ obligations[obligation].status = "terminal"
    /\ (obligations[obligation].resourcePresent
        \/ \E assignment \in Assignments :
             /\ assignments[assignment].obligation = obligation
             /\ (assignments[assignment].resourcesPresent
                 \/ assignments[assignment].state # "retired"))

EventuallyContinuity ==
    (obligations[Parent].exists
     /\ obligations[Parent].status = "open"
     /\ obligations[Parent].desired = "progressing")
    ~> ContinuitySatisfied(Parent)

EventuallyAllOpenObligationsProgress ==
    \A obligation \in Obligations :
      (obligations[obligation].exists
       /\ obligations[obligation].status = "open"
       /\ obligations[obligation].desired = "progressing")
      ~> ContinuitySatisfied(obligation)

EventuallyAcceptedContinuationResolves ==
    operation.state = "admitted" ~> operation.state = "committed"

EventuallyTerminalObligationsClean ==
    \A obligation \in Obligations :
      TerminalCleanupPending(obligation) ~> ObligationClean(obligation)

====
