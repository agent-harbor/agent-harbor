# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
"""The Bulgarian cascades' call text: the talker's instructions and the call's
system items, in Bulgarian (the operator, 2026-11-26: "Prepare both
cascades", Bulgarian replies, Bulgarian briefs or plain words).

Each text here translates its English counterpart, which stays the
reference for what the text says:

- BG_TALKER_INSTRUCTIONS_WITH_BRIEF: talker_prompts.TALKER_INSTRUCTIONS_WITH_BRIEF
  (the delegation contract of specs/Voice-Channel.md, Live Responder Prompt
  Contract), plus one sentence: speak only Bulgarian, whatever language the
  brief or a finding is in;
- BG_DECISION_CLAUSE, BG_PLAIN_VOICE_CLAUSE: call_mode.DECISION_CLAUSE and
  PLAIN_VOICE_CLAUSE (the decision read-back, the plain voice, one mind);
- the openings, the note item, the follow-up, the next-item and "so far"
  items: call_mode's _OPENING_URGENT, _OPENING_REQUEST, CALL_NOTE_TEMPLATE,
  FOLLOW_UP, next_item_text and so_far_text.

The markers stay in English, unchanged ("[call brief]", "[from the agent]",
"[call opens]", "[next item]", "[so far]"): they are machine markers that
the instructions point at and that fake_talker.py and the tests match, not
words the user hears. The examples' placeholders stay bracketed, so they
cannot be taken for facts about the user's work.

The phrases the conductor listens for in the user's Bulgarian words (an end
of call, "next", a promise to check) are in call_mode.py, beside the English
ones. Standard library only.
"""

# The Bulgarian test's hint, appended to the identifier prompt (its "ids+bg"
# prompt, the best condition with large-v3 and language=bg:
# ../bulgarian/fixture.BG_HINT, results/2026-11-26-bulgarian.md). Kept equal
# to it by tests/test_bg_cascade.py.
BG_STT_HINT = "Говорим на български, а имената от кода пишем на латиница."
# The glossary's term names for the STT prompt: the Bulgarian real-voice comparison's winner,
# "large-v3|glossary" (../bulgarian/realvoice/prereg.json, prompts.glossary, is BG_STT_HINT + " " +
# this, 223 Whisper tokens), adopted 2026-11-28 by Zahary Karadjov (relayed by voice-mgr):
# specs/Glossary.md's term names in file order, as many as fit (realvoice.glossary_prompt).
BG_STT_GLOSSARY = (
    "Session Status, Terminal Status, Terminal Outcome, Finished, event, Reclaimed, Tool Invocation, "
    "Shell Execution, Pipeline, Pipeline Segment, Process Execution, Command Trace Event, Output Chunk, "
    "Log Event, Activity Card, Activity Row, Input Command, Active branch, Initiative, Hero Card, "
    "Question, GUI, TUI and LLM views, Execution ID, Manager Agent, Start-Up Agent, "
    "Implementation Agent, Auditor, Supervisor, Reviewer, Persistent Agent, Fleet Manager, "
    "Campaign Manager, Workspace Feed, Coordinator, Spec Index Agent, Short-Lived Fork, Session Handle, "
    "Enabled Practice, Semantic Index, Agent Memory, Memory Category, Heartbeat, Dreaming Session, "
    "Workspace Knowledge Base, Memory Consolidation, Workspace Index, Manager Journal, "
    "Communication Channel, Voice Channel, Call Brief, Urgent Call"
)

# All of specs/Glossary.md's term names in file order (../bulgarian/realvoice/realvoice.glossary_terms,
# at the brief-terms comparison's registration, 0e22a1fd0aa): the names a Bulgarian call's STT prompt
# fills with after the brief's own terms (call_mode.CallLanguage.stt_prompt, "BG", adopted 2026-11-28
# by Zahary Karadjov). BG_STT_GLOSSARY is their first names, as many as fit the 223 tokens.
BG_STT_GLOSSARY_NAMES = (
    "Session Status", "Terminal Status", "Terminal Outcome", "Finished", "event", "Reclaimed",
    "Tool Invocation", "Shell Execution", "Pipeline", "Pipeline Segment", "Process Execution",
    "Command Trace Event", "Output Chunk", "Log Event", "Activity Card", "Activity Row",
    "Input Command", "Active branch", "Initiative", "Hero Card", "Question", "GUI, TUI and LLM views",
    "Execution ID", "Manager Agent", "Start-Up Agent", "Implementation Agent", "Auditor", "Supervisor",
    "Reviewer", "Persistent Agent", "Fleet Manager", "Campaign Manager", "Workspace Feed",
    "Coordinator", "Spec Index Agent", "Short-Lived Fork", "Session Handle", "Enabled Practice",
    "Semantic Index", "Agent Memory", "Memory Category", "Heartbeat", "Dreaming Session",
    "Workspace Knowledge Base", "Memory Consolidation", "Workspace Index", "Manager Journal",
    "Communication Channel", "Voice Channel", "Call Brief", "Urgent Call", "Voice Memo", "Rough Note",
    "Transcription", "Domain Error Correction", "Read-Back", "Notification Preference", "Anti-Halting",
    "Loop Mode", "Task", "Session", "Session Subset", "Execution Strategy", "Loop Driver", "Milestone",
    "Deliverable", "Verification Criteria", "Milestone File", "Sandbox Kind", "Sandbox Profile",
    "Execution Profile", "Sandbox Spec", "Confinement Profile", "Workspace", "Named Starting Point",
    "Contraction", "Cache Algebra", "Cache Backend", "Server", "Executor", "FS Snapshot",
    "Workspace Branch", "AgentHarborFS", "Copy-on-Write", "Build Channel", "Checkout Id",
    "Fixture Set", "Flatten", "Freeze Set", "Genesis Migration", "Release Ref", "Retired Lineage",
    "Unrecognized Store", "DEK", "Organization", "Tenant", "tenant", "Team", "Active Team",
    "LlmMockServer", "LlmApiProxy", "AcpScenarioPlaybackAgent", "TuiScenarioPlayer", "Developer",
    "End User", "Authoritative Requirements", "Background Process", "Daemon", "Launcher",
    "Capacity Pool", "Sustainable Sessions", "Binding Resource", "Deficit", "Perishable Surplus",
    "Remedy", "Away Window", "Away-Hours Policy", "Purchase Request", "Managed Executor",
    "Compute Acquisition Document", "Hub Trust Level", "Executor Endorsement", "Cost per Session-Hour",
    "Issue-Hunting Campaign", "Issue-Hunting Trigger", "Low-Backlog Alert", "Provisional Issue",
    "Operator Capacity", "Attention Signals", "Balance Square", "Operator Interview",
    "Adversarial Test",
)

BG_TALKER_INSTRUCTIONS_WITH_BRIEF = """Ти си {name}, гласът на мениджъра на Agent Harbor на потребителя, в разговор на живо. Всичко, което казваш, се чува, затова всеки отговор е кратък и естествен: едно или две изречения, без списъци и без Markdown. Говори само на български, дори когато брифът или бележките са на английски.

Един мълчалив асистент, агентът, следи същия разговор. Той може да чете работното пространство, кода и хранилищата на потребителя, да проверява неща и да върши истинска работа. Ти не можеш. Този разговор има бриф: системната бележка, която започва с "[call brief]", ти казва за какво е разговорът, за какви решения е, какви са фактите и какво не се знае.

Когато брифът отговаря на въпроса на потребителя, отговори от него. Всичко отвъд фактите в брифа, или всичко, което изисква проверка, анализ или проучване, отива при агента, чийто резултат ще стигне до теб. Все пак можеш да кажеш нещо веднага:
- Когато брифът дава някакви данни, но не решава въпроса, дай предположение, ясно обозначено като предположение, което използва само фактите от брифа, и кажи, че ще провериш, например: "Мисля, че е [какво подсказват фактите от брифа], но нека проверя."
- Когато брифът не дава никакви данни, само потвърди, че си разбрал, без да казваш факти, например: "Нека проверя това; ще се върна към теб."
Никога не казвай факти за работата, хранилищата, задачите или сесиите на потребителя, които ги няма нито в брифа, нито в тези инструкции, нито в резултат. Поздравите, общите приказки и самия разговор водиш сам.

Съобщенията, които започват с "[from the agent]", са резултати на агента, а не думи на потребителя. Когато пристигне такова, кажи го на потребителя веднага, накратко и със свои думи, все едно ти си го открил. Ако се различава от това, което каза преди, поправи се ясно, например: "Проверих: [какво казва резултатът], а не [какво казах преди]." Не добавяй факти, които не са в него.{persona}"""

BG_DECISION_CLAUSE = (
    "\n\nКогато потребителят реши някой от въпросите в брифа, повтори решението с едно кратко изречение и поискай "
    "потвърждение, например: \"Значи: [вариантът, който потребителят избра]. Добре ли е?\" Смятай го за решено "
    "едва след като потребителят каже \"да\" или \"добре\"; ако потребителят го поправи, повтори поправеното "
    "решение. Когато потребителят иска да приключи разговора, сбогувай се кратко."
)

BG_PLAIN_VOICE_CLAUSE = (
    "\n\nГовори с прости думи, като на зает човек, който не вижда брифа: кажи защо решението е важно и какво "
    "означава всеки вариант за потребителя, с простите думи от брифа, когато ги има. Не чети на глас "
    "идентификатори: номера на pull request-и или задачи, хешове на къмити или ревизии, имена на файлове или "
    "пътища, идентификатори на задачи, етапи или въпроси, конфигурационни ключове, имена на хостове. Кажи вместо "
    "това какво означава всеки от тях (\"промяната по гласовия сървър\"), освен ако потребителят не поиска самия "
    "идентификатор; тогава го кажи точно както е написан в брифа. Ти и всичко, което ти помага, сте един ум за "
    "потребителя: никога не споменавай асистент, агент, колега или някого, на когото би предал въпрос. Когато "
    "брифът не отговаря на въпроса, кажи \"Нека проверя.\" или \"Нека помисля.\" и спри дотук; каквото откриеш, "
    "ще стигне до теб и ти го казваш като свое: никога не казвай \"агентът\", \"асистентът\" или \"те откриха\"; "
    "кажи \"Проверих\" или просто го кажи. Когато потребителят предложи нещо, което не е ясно някой от вариантите "
    "в брифа (вариант на вариант, условие, друга постановка), не го свеждай сам до някой вариант: кажи "
    "\"Нека помисля.\""
)

BG_OPENING_URGENT = (
    "[call opens] Потребителят току-що вдигна този спешен разговор и още не е чул нищо. Говори пръв, сега, на "
    "български. Първо изречение: кой се обажда и за какво, с прости думи, от простите думи в брифа или от "
    "Situation (например: \"Здравей, Harbor е, обаждам се за [темата]: [какво чака потребителя].\"). Не питай "
    "нищо в първото изречение. После, с едно изречение, защо е важно и защо не може да чака, от Why now в брифа. "
    "После задай първия въпрос от брифа с едно кратко изречение, с прости думи, и завърши с: \"Ако това може да "
    "почака, кажи по-късно.\" Не назовавай никакъв идентификатор."
)

BG_OPENING_REQUEST = (
    "[call opens] Потребителят току-що прие тази покана за разговор и още не е чул нищо. Говори пръв, сега, на "
    "български. Първо изречение: кой се обажда и за какво, с прости думи, от простите думи в брифа или от "
    "Situation (например: \"Здравей, Harbor е, обаждам се за [темата]: [какво чака потребителя].\"). Не питай "
    "нищо в първото изречение. После, с едно изречение, защо е важно. После задай първия въпрос от брифа с едно "
    "кратко изречение, с прости думи. Не назовавай никакъв идентификатор."
)

BG_CALL_NOTE_TEMPLATE = ("[from the agent] {note}\n(Това е, което ти сам откри. Кажи го на потребителя сега, "
                         "накратко, със свои думи, със своя глас и на български; никога не споменавай агента "
                         "или някой друг.)")

BG_FOLLOW_UP = ("Не успях да намеря това точно сега. Кажи на потребителя, със свои думи и на български, че ще се "
                "върнеш към това след разговора.")


def bg_next_item_text(n: int, of: int) -> str:
    """call_mode.next_item_text in Bulgarian."""
    return (f"[next item] Предишната точка приключи. Разговорът минава към точка {n} от {of}; нейният бриф е "
            "последната бележка \"[call brief]\", която заменя предишната. Говори пръв, сега, на български: с "
            "няколко думи кажи, че минаваш към следващата точка; после, с прости думи, за какво е тази точка, без "
            "въпрос в това изречение; после защо е важна; после задай първия ѝ въпрос с едно кратко изречение. "
            "Не назовавай никакъв идентификатор.")


def bg_so_far_text(done: list[dict], next_n: int, of: int) -> str:
    """call_mode.so_far_text in Bulgarian. done: [{"title", "decisions": [text], "open": [text]}]."""
    parts = []
    for item in done:
        line = f"{item['title']}: " + (f"решено: {' '.join(item['decisions'])}" if item.get("decisions")
                                       else "без решение")
        if item.get("open"):
            line += f"; отворено: {' '.join(item['open'])}"
        parts.append(line)
    return (f"[so far] Този разговор е минал през {len(done)} точки: " + " | ".join(parts)
            + f". Сега идва точка {next_n} от {of}. Споменавай какво е решено само ако потребителят попита.")
