# LLM-as-a-Judge and Agent-as-a-Judge

<!-- cspell:words AACL Aditya Ahmet Aleithan Aleksandra AlpacaEval Althammer Anastasios Angelopoulos Arawjo Arjun Arkady Arkhangorodsky Balázs Beyza Binghuai Björn Bohan Boyeau Brahman Caiqi CALM Changsheng Chao Chawla Chenguang Chiang Chiyu Choi Chun Chungpa COLM Cuadron D'Souza Dacheng Dawei Debias debiasing Debojyoti DeepCRCEval DevAI Diao Dmitrii Dongping Dorner Dubois Dutta Ermis ETAPS EvalGen Fadaee Faeze Fangyi Fannjiang FASE Feng Fengjun Florian Galambosi Geyer Ghosh Gias Gladen Haitao Haolin Haoran Hardt Hartmann Hashimoto Hofstatter Hongchao Hongru Hooker Huan ICML IJCNLP Jaehun Jeong jiang Jiawei Jiayi Jing Jitendra Jongwon Junyi Jürgen Kaicheng Kangwook Kapoor Keke Khizbullin Koyejo Krishnamoorthi Liang Lianmin Longpre Malik Marzieh Meijia Meng Mingchen Minjie Mohajer Moniz Moritz Nan Nastl Neelabh Neur Nitesh Nnorom Nuno Pang Panickssery Parameswaran PatchDiff Peiyi pereira Piktus PoLL Popa Pradel Qian Qiancheng Qihui Raghuraman Rajat Raluca recalibrated Reem Renliang Rogan Ruikai Runyang Sanmi Sayash Schmidhuber Shayne Sheng Shikun Shiqi Shivalika Shreya Sijun Singh Sinha Siyuan Sohn Soroush Stoica Sunyuan SWRBench Tatsunori Tian Tianyu Tiezheng Tijana Uddin Verga Vikas Vosoughi Weicheng Wenhua Wenjie Wenyi Xiangliang Xiaojia Xiaosen Xing Xingjian Xiong Yanbo Yangyang Yann Yejin Yidong Yiming Ying Yixin Yixuan Yiyang Yonghao Yongqi Yosef Yuandong Yulai Yunbo Yuntian Yunyang Yushi Zamfirescu Zechun Zefan zeng Zhang Zhanghao Zheng Zhengran Zhifang Zhong Zhongxin Zhuang Zhuge Zhuohan Zhuohao Zihan Zrnic Üstün -->

This note preserves the published work on using language models and agents as
judges that shaped the judging and scoring design of
[Adversarial Code-Review Measurement](../../../specs/Adversarial-Review-Measurement.md)
(review-bench). That spec cites these works from its
[References](../../../specs/Adversarial-Review-Measurement.md#references)
section. This note records, for each work, what it found and how review-bench
uses it.

The survey behind it was carried out on 2026-10-23. Every arXiv identifier and
title below was checked against the arXiv metadata on that date, and so was every
author list. A venue is named only where the arXiv record itself states it
(`comment` or `journal_ref`). Venues reported elsewhere but not confirmed there
are left out. Key findings are taken from the papers' abstracts, unless the entry
says otherwise.

## Offline copies

Run `just download-research-papers` from the repository root. It reads
[LLM-As-A-Judge.papers.json](LLM-As-A-Judge.papers.json), which pins every
paper to an arXiv version and the sha256 of its PDF. The PDFs land in
`resources/papers/LLM-As-A-Judge/<key>.pdf`, which is gitignored. Files that
are already present with the right hash are skipped, and a hash mismatch fails
the run. The script is `scripts/download-research-papers.sh`.

The PDFs are deliberately not committed. Most of these papers are distributed
under the arXiv non-exclusive distribution license, which does not permit
redistribution. The workspace is also removing binary bulk from git history.
The manifest records each paper's license as shown on its arXiv page.

Each entry below gives its arXiv link and its offline path.

## Agentic judges

### zhuge-2024

Mingchen Zhuge, Changsheng Zhao, Dylan Ashley, Wenyi Wang, Dmitrii Khizbullin,
Yunyang Xiong, Zechun Liu, Ernie Chang, Raghuraman Krishnamoorthi, Yuandong
Tian, Yangyang Shi, Vikas Chandra and Jürgen Schmidhuber. _Agent-as-a-Judge:
Evaluate Agents with Agents._ 2024.
[arXiv:2410.10934](https://arxiv.org/abs/2410.10934v2) (v2). Offline:
`resources/papers/LLM-As-A-Judge/zhuge-2024.pdf`.

- **Key finding.** An agentic judge that uses tools scores intermediate
  requirements on DevAI, a benchmark of 55 development tasks with 365
  annotated requirements. It clearly outperforms an LLM-as-a-Judge, and is
  about as reliable as human evaluators. The evidence comes from requirement
  satisfaction, not from adjudicating bug claims.
- **How review-bench uses it.** The judge works in its own checkout and runs
  the cited tests
  ([§ Adjudication](../../../specs/Adversarial-Review-Measurement.md#adjudication-by-the-review-manager)).

### Background surveys

- Fangyi Yu. _When AIs Judge AIs: The Rise of Agent-as-a-Judge Evaluation for
  LLMs._ 2025. [arXiv:2508.02994](https://arxiv.org/abs/2508.02994v1) (v1).
  Offline: `resources/papers/LLM-As-A-Judge/yu-2025.pdf`.
- Runyang You, Hongru Cai, Caiqi Zhang, Qiancheng Xu, Meng Liu, Tiezheng Yu,
  Yongqi Li and Wenjie Li. _Agent-as-a-Judge._ 2026.
  [arXiv:2601.05111](https://arxiv.org/abs/2601.05111v1) (v1). Offline:
  `resources/papers/LLM-As-A-Judge/you-2026.pdf`.

Both survey planning, tool-using, multi-agent and memory-equipped judges, and
the trade-offs between reliability, cost and agreement with humans. Neither
gives a protocol that review-bench lacks. They are kept as background.

## Judge biases

### zheng-2023

Lianmin Zheng, Wei-Lin Chiang, Ying Sheng, Siyuan Zhuang, Zhanghao Wu, Yonghao
Zhuang, Zi Lin, Zhuohan Li, Dacheng Li, Eric P. Xing, Hao Zhang, Joseph E.
Gonzalez and Ion Stoica. _Judging LLM-as-a-Judge with MT-Bench and Chatbot
Arena._ NeurIPS 2023 Datasets and Benchmarks Track.
[arXiv:2306.05685](https://arxiv.org/abs/2306.05685v4) (v4). Offline:
`resources/papers/LLM-As-A-Judge/zheng-2023.pdf`.

- **Key finding.** Strong judges agree with human preferences over 80% of the
  time, about the level at which humans agree with each other. The paper
  documents position bias, verbosity bias, self-enhancement bias and limited
  reasoning.
- **How review-bench uses it.** It is the baseline bias taxonomy behind the
  [bias controls](../../../specs/Adversarial-Review-Measurement.md#adjudication-by-the-review-manager).
  An 80% agreement rate still means one verdict in five can be wrong, which is
  why the judge's error is measured and corrected for.

### wang-2023

Peiyi Wang, Lei Li, Liang Chen, Zefan Cai, Dawei Zhu, Binghuai Lin, Yunbo Cao,
Qi Liu, Tianyu Liu and Zhifang Sui. _Large Language Models are not Fair
Evaluators._ 2023. [arXiv:2305.17926](https://arxiv.org/abs/2305.17926v2) (v2).
Offline: `resources/papers/LLM-As-A-Judge/wang-2023.pdf`.

- **Key finding.** Swapping the order in which candidates are presented flips
  verdicts. The paper proposes judging both orders, and asking for evidence
  before the verdict with several samples.
- **How review-bench uses it.** Each finding is judged in a session of its own,
  and a subsample is judged twice (bias control 3 in
  [§ Adjudication](../../../specs/Adversarial-Review-Measurement.md#adjudication-by-the-review-manager)).

### shi-2024

Lin Shi, Chiyu Ma, Wenhua Liang, Xingjian Diao, Weicheng Ma and Soroush
Vosoughi. _Judging the Judges: A Systematic Study of Position Bias in
LLM-as-a-Judge._ AACL-IJCNLP 2025.
[arXiv:2406.07791](https://arxiv.org/abs/2406.07791v9) (v9). Offline:
`resources/papers/LLM-As-A-Judge/shi-2024.pdf`.

- **Key finding.** Position bias is systematic rather than noise. It grows
  when the quality gap between the options is small.
- **How review-bench uses it.** The hardest findings to call are the most
  exposed to order effects, so no finding is judged next to another (bias
  control 3).

### dubois-2024

Yann Dubois, Balázs Galambosi, Percy Liang and Tatsunori B. Hashimoto.
_Length-Controlled AlpacaEval: A Simple Way to Debias Automatic Evaluators._
COLM 2024. [arXiv:2404.04475](https://arxiv.org/abs/2404.04475v2) (v2).
Offline: `resources/papers/LLM-As-A-Judge/dubois-2024.pdf`.

- **Key finding.** Automatic judges prefer longer outputs. Controlling for
  length with a regression raises the benchmark's Spearman correlation with
  Chatbot Arena from 0.94 to 0.98.
- **How review-bench uses it.** Finding text is capped and rendered into a
  fixed template before judging (bias control 2). The spec does not yet fit a
  length regression on audited findings, which this paper would support.

### ye-2024

Jiayi Ye, Yanbo Wang, Yue Huang, Dongping Chen, Qihui Zhang, Nuno Moniz, Tian
Gao, Werner Geyer, Chao Huang, Pin-Yu Chen, Nitesh V. Chawla and Xiangliang
Zhang. _Justice or Prejudice? Quantifying Biases in LLM-as-a-Judge._ 2024.
[arXiv:2410.02736](https://arxiv.org/abs/2410.02736v2) (v2). Offline:
`resources/papers/LLM-As-A-Judge/ye-2024.pdf`.

- **Key finding.** The CALM framework measures twelve judge biases, including
  authority, bandwagon, verbosity, sentiment and self-enhancement, by
  automated perturbation. Strong judges remain biased on specific tasks.
- **How review-bench uses it.** The reviewer's own severity and confidence
  claims are removed before judging, because they act as authority cues (bias
  control 2). CALM's perturbations are a candidate for periodic bias
  regression tests.

### panickssery-2024

Arjun Panickssery, Samuel R. Bowman and Shi Feng. _LLM Evaluators Recognize and
Favor Their Own Generations._ 2024.
[arXiv:2404.13076](https://arxiv.org/abs/2404.13076v1) (v1). Offline:
`resources/papers/LLM-As-A-Judge/panickssery-2024.pdf`.

- **Key finding.** Out of the box, models distinguish their own text from that
  of other models and of humans with non-trivial accuracy. After fine-tuning,
  self-recognition correlates linearly with the strength of self-preference.
- **How review-bench uses it.** No judge related to the author is used, and
  blinding is measured rather than assumed, because it removes labels but not
  style (bias controls 1 and 2).

### li-2025

Dawei Li, Renliang Sun, Yue Huang, Ming Zhong, Bohan Jiang, Jiawei Han,
Xiangliang Zhang, Wei Wang and Huan Liu. _Preference Leakage: A Contamination
Problem in LLM-as-a-judge._ ICLR 2026.
[arXiv:2502.01534](https://arxiv.org/abs/2502.01534v3) (v3). Offline:
`resources/papers/LLM-As-A-Judge/li-2025.pdf`.

- **Key finding.** Judges favour models related to them: the same model, a
  model in an inheritance relation such as distillation, or a model of the same
  family. The bias is harder to detect than previously known judge biases.
- **How review-bench uses it.** Judge eligibility is defined by a relatedness
  graph, not by family alone (bias control 1).

## Juries and agreement

### verga-2024

Pat Verga, Sebastian Hofstatter, Sophia Althammer, Yixuan Su, Aleksandra
Piktus, Arkady Arkhangorodsky, Minjie Xu, Naomi White and Patrick Lewis.
_Replacing Judges with Juries: Evaluating LLM Generations with a Panel of
Diverse Models._ 2024. [arXiv:2404.18796](https://arxiv.org/abs/2404.18796v2)
(v2). Offline: `resources/papers/LLM-As-A-Judge/verga-2024.pdf`.

- **Key finding.** A panel of smaller judges from disjoint model families
  outperforms a single large judge, shows less intra-model bias, and costs over
  seven times less.
- **How review-bench uses it.** Each finding is judged by a jury of three
  unrelated judges with a majority verdict (bias control 4).

### tan-2024

Sijun Tan, Siyuan Zhuang, Kyle Montgomery, William Y. Tang, Alejandro Cuadron,
Chenguang Wang, Raluca Ada Popa and Ion Stoica. _JudgeBench: A Benchmark for
Evaluating LLM-based Judges._ ICLR 2025.
[arXiv:2410.12784](https://arxiv.org/abs/2410.12784v2) (v2). Offline:
`resources/papers/LLM-As-A-Judge/tan-2024.pdf`.

- **Key finding.** On response pairs whose correctness is objective, spanning
  knowledge, reasoning, math and coding, strong judges perform only slightly
  better than chance.
- **How review-bench uses it.** Agreement between judges is reported as
  consistency, never as correctness, and judges are admitted by measured
  accuracy on the corpus (bias controls 4 and 5).

### jiang-2025

Hongchao Jiang, Yiming Chen, Yushi Cao, Hung-yi Lee and Robby T. Tan.
_CodeJudgeBench: Benchmarking LLM-as-a-Judge for Coding Tasks._ 2025.
[arXiv:2507.10535](https://arxiv.org/abs/2507.10535v2) (v2). Offline:
`resources/papers/LLM-As-A-Judge/jiang-2025.pdf`.

- **Key finding.** Twenty-six judges are tested on judging code generation,
  repair and unit-test generation. Thinking models do better. The survey also reports, from the paper's body and not re-checked here,
  substantial run-to-run randomness and
  sensitivity to response order and to misleading comments in the code.
- **How review-bench uses it.** Repeat judging measures each judge's
  self-agreement, judges are recalibrated when their model changes, and
  comments that address the judge are flagged (bias controls 2, 3 and 5).

## Statistical validity with few human labels

### angelopoulos-2023

Anastasios N. Angelopoulos, Stephen Bates, Clara Fannjiang, Michael I. Jordan
and Tijana Zrnic. _Prediction-Powered Inference._ 2023.
[arXiv:2301.09633](https://arxiv.org/abs/2301.09633v4) (v4). Offline:
`resources/papers/LLM-As-A-Judge/angelopoulos-2023.pdf`.

- **Key finding.** Valid confidence intervals can be built from a small
  gold-labelled set combined with many predictions from any model.
- **How review-bench uses it.** The human audit is the gold set and the jury's
  verdicts are the predictions, giving prediction-powered precision
  ([§ Scoring](../../../specs/Adversarial-Review-Measurement.md#scoring)).

### boyeau-2024

Pierre Boyeau, Anastasios N. Angelopoulos, Nir Yosef, Jitendra Malik and
Michael I. Jordan. _AutoEval Done Right: Using Synthetic Data for Model
Evaluation._ 2024. [arXiv:2403.07008](https://arxiv.org/abs/2403.07008v3) (v3).
Offline: `resources/papers/LLM-As-A-Judge/boyeau-2024.pdf`.

- **Key finding.** Applies prediction-powered inference to model evaluation
  with an AI evaluator and few human labels. It increases the effective
  human-labelled sample size by up to 50% in experiments with GPT-4.
- **How review-bench uses it.** It is the template for scoring each model's
  precision ([§ Scoring](../../../specs/Adversarial-Review-Measurement.md#scoring)).

### lee-2025

Chungpa Lee, Thomas Zeng, Jongwon Jeong, Jy-yong Sohn and Kangwook Lee. _How to
Correctly Report LLM-as-a-Judge Evaluations._ ICML 2026.
[arXiv:2511.21140](https://arxiv.org/abs/2511.21140v4) (v4). Offline:
`resources/papers/LLM-As-A-Judge/lee-2025.pdf`.

- **Key finding.** Imperfect judge sensitivity and specificity bias naive
  evaluation scores. A plug-in correction gives confidence intervals that
  cover the uncertainty of both the test set and a human-labelled calibration
  set, and allocates calibration samples adaptively.
- **How review-bench uses it.** Calibration-corrected precision uses this
  Rogan–Gladen-style correction and its interval
  ([§ Scoring](../../../specs/Adversarial-Review-Measurement.md#scoring)).

### dorner-2024

Florian E. Dorner, Vivian Y. Nastl and Moritz Hardt. _Limits to scalable
evaluation at the frontier: LLM as Judge won't beat twice the data._ ICLR 2025. [arXiv:2410.13341](https://arxiv.org/abs/2410.13341v4) (v4). Offline:
`resources/papers/LLM-As-A-Judge/dorner-2024.pdf`.

- **Key finding.** When the judge is no more accurate than the evaluated
  model, no debiasing method can reduce the ground-truth labels needed by more
  than half.
- **How review-bench uses it.** The human audit is sized as an absolute count
  per model, because judge volume cannot replace it (bias control 6).

### jung-2024

Jaehun Jung, Faeze Brahman and Yejin Choi. _Trust or Escalate: LLM Judges with
Provable Guarantees for Human Agreement._ 2024.
[arXiv:2407.18370](https://arxiv.org/abs/2407.18370v1) (v1). Offline:
`resources/papers/LLM-As-A-Judge/jung-2024.pdf`.

- **Key finding.** A judge that estimates its own confidence can abstain or
  escalate through a cascade of judges, and so guarantee a chosen level of
  human agreement at a reported coverage.
- **How review-bench uses it.** Abstention and escalation, with the share of
  findings that reached a verdict published (bias control 7).

### shankar-2024

Shreya Shankar, J. D. Zamfirescu-Pereira, Björn Hartmann, Aditya G.
Parameswaran and Ian Arawjo. _Who Validates the Validators? Aligning
LLM-Assisted Evaluation of LLM Outputs with Human Preferences._ 2024.
[arXiv:2404.12272](https://arxiv.org/abs/2404.12272v1) (v1). Offline:
`resources/papers/LLM-As-A-Judge/shankar-2024.pdf`.

- **Key finding.** People's grading criteria change as they grade outputs
  ("criteria drift"). This is taken from the paper's body via the survey,
  and was not re-checked here.
- **How review-bench uses it.** The rubric is versioned, and audit
  disagreements feed its revisions (bias control 8).

## Adversarial robustness and gaming

### zhao-2025

Yulai Zhao, Haolin Liu, Dian Yu, Sunyuan Kung, Meijia Chen, Haitao Mi and Dong
Yu. _One Token to Fool LLM-as-a-Judge._ 2025.
[arXiv:2507.08794](https://arxiv.org/abs/2507.08794v3) (v3). Offline:
`resources/papers/LLM-As-A-Judge/zhao-2025.pdf`.

- **Key finding.** Superficial "master key" inputs, such as a lone colon or a
  generic reasoning opener, consistently elicit false-positive verdicts from
  generative judges, including leading proprietary models.
- **How review-bench uses it.** Calibration runs plant canary findings, and a
  canary judged valid blocks publication (bias control 5).

### zheng-2024

Xiaosen Zheng, Tianyu Pang, Chao Du, Qian Liu, Jing Jiang and Min Lin.
_Cheating Automatic LLM Benchmarks: Null Models Achieve High Win Rates._ ICLR
2025 (oral). [arXiv:2410.07137](https://arxiv.org/abs/2410.07137v2) (v2).
Offline: `resources/papers/LLM-As-A-Judge/zheng-2024.pdf`.

- **Key finding.** A null model that always outputs the same response reaches
  an 86.5% length-controlled win rate on AlpacaEval 2.0.
- **How review-bench uses it.** Gaming a known judge is cheap, so live judge
  prompts and canaries stay private until retired
  ([§ Leaderboard](../../../specs/Adversarial-Review-Measurement.md#leaderboard)).

## Code-review benchmarks and test oracles

### wang-pradel-liu-2025

You Wang, Michael Pradel and Zhongxin Liu. _Are "Solved Issues" in SWE-bench
Really Solved Correctly? An Empirical Study._ 2025.
[arXiv:2503.15223](https://arxiv.org/abs/2503.15223v2) (v2). Offline:
`resources/papers/LLM-As-A-Judge/wang-pradel-liu-2025.pdf`.

- **Key finding.** 7.8% of patches counted as correct fail the
  developer-written test suite, and 29.6% of plausible patches behave
  differently from the ground-truth patch.
- **How review-bench uses it.** A reviewer's passing test is weak evidence on
  its own, so the judge runs it before and after the fix, checks what it
  asserts, and runs the project's verification
  ([§ Adjudication](../../../specs/Adversarial-Review-Measurement.md#adjudication-by-the-review-manager)).

### aleithan-2024

Reem Aleithan, Haoran Xue, Mohammad Mahdi Mohajer, Elijah Nnorom, Gias Uddin
and Song Wang. _SWE-Bench+: Enhanced Coding Benchmark for LLMs._ 2024.
[arXiv:2410.06992](https://arxiv.org/abs/2410.06992v2) (v2). Offline:
`resources/papers/LLM-As-A-Judge/aleithan-2024.pdf`.

- **Key finding.** 32.67% of successful patches had their solution in the
  issue report or comments, 31.08% passed only because of weak tests, and over
  94% of the issues predate the models' knowledge cutoffs.
- **How review-bench uses it.** Tasks drawn from public history are flagged and
  reported separately, and the leaderboard's private split uses changes made
  after the measured models' training cutoffs
  ([§ Benchmark corpus](../../../specs/Adversarial-Review-Measurement.md#benchmark-corpus)).

### zeng-2025

Zhengran Zeng, Ruikai Shi, Keke Han, Yixin Li, Kaicheng Sun, Yidong Wang,
Zhuohao Yu, Rui Xie, Wei Ye and Shikun Zhang. _SWR-Bench: Assessing LLM
Performance in Real-World Code Review Comment Generation._ 2025.
[arXiv:2509.01494](https://arxiv.org/abs/2509.01494v2) (v2). Offline:
`resources/papers/LLM-As-A-Judge/zeng-2025.pdf`.

- **Key finding.** A benchmark of 1,000 manually verified pull requests with
  full project context. An LLM judge checks whether generated reviews cover
  ground-truth issues, with about 90% agreement with humans. Current tools
  underperform, and are best at functional errors.
- **How review-bench uses it.** Recall against ground truth is published
  beside precision ([§ Scoring](../../../specs/Adversarial-Review-Measurement.md#scoring)).

### lu-2024

Junyi Lu, Xiaojia Li, Zihan Hua, Lei Yu, Shiqi Cheng, Li Yang, Fengjun Zhang
and Chun Zuo. _DeepCRCEval: Revisiting the Evaluation of Code Review Comment
Generation._ FASE 2025.
[arXiv:2412.18291](https://arxiv.org/abs/2412.18291v2) (v2). Offline:
`resources/papers/LLM-As-A-Judge/lu-2024.pdf`.

- **Key finding.** Text-similarity metrics evaluate review comments poorly, and
  fewer than 10% of benchmark comments are of high quality. LLM evaluators cut
  evaluation time and cost by about 89% and 90%.
- **How review-bench uses it.** It supports rubric-based judging of review
  findings, anchored on human labels.

### pereira-2026

Kristen Pereira, Neelabh Sinha, Rajat Ghosh and Debojyoti Dutta. _CR-Bench:
Evaluating the Real-World Utility of AI Code Review Agents._ 2026.
[arXiv:2603.11078](https://arxiv.org/abs/2603.11078v1) (v1). Offline:
`resources/papers/LLM-As-A-Judge/pereira-2026.pdf`.

- **Key finding.** Code-review agents designed to find every hidden issue can
  have a low signal-to-noise ratio, which resolution rates alone hide.
- **How review-bench uses it.** The value score charges for invalid findings
  ($\lambda$), and recall is published beside precision
  ([§ Scoring](../../../specs/Adversarial-Review-Measurement.md#scoring)).

## Leaderboard integrity

### singh-2025

Shivalika Singh, Yiyang Nan, Alex Wang, Daniel D'Souza, Sayash Kapoor, Ahmet
Üstün, Sanmi Koyejo, Yuntian Deng, Shayne Longpre, Noah A. Smith, Beyza Ermis,
Marzieh Fadaee and Sara Hooker. _The Leaderboard Illusion._ 2025.
[arXiv:2504.20879](https://arxiv.org/abs/2504.20879v2) (v2). Offline:
`resources/papers/LLM-As-A-Judge/singh-2025.pdf`.

- **Key finding.** Undisclosed private testing of many variants, selective
  retraction of results and unequal data access distort Chatbot Arena
  rankings. One provider tested 27 private variants before a release.
- **How review-bench uses it.** Every variant measured for a board is shown,
  every ranked model faces the same tasks, and ranks are shown as bands
  ([§ Leaderboard](../../../specs/Adversarial-Review-Measurement.md#leaderboard)).

## Open risks the literature flags

Review-bench cannot fully remove these. Its
[methodology write-up](../../../specs/Adversarial-Review-Measurement.md#methodology-write-up)
states them.

- **The judge may be weaker than the reviewers.** A judge cannot confirm
  findings beyond its own ability, and debiasing saves at most half the labels
  ([dorner-2024](#dorner-2024)). Hard true positives may come out
  indeterminate or invalid, which biases scores against the strongest models.
- **Style survives blinding**, and undisclosed distillation makes relatedness
  incomplete ([panickssery-2024](#panickssery-2024), [li-2025](#li-2025)).
- **Ground truth is not representative.** Seeded defects and decoys differ from
  real findings, so calibration may not transfer. Prediction-powered inference
  on audited real findings addresses this, at the cost of human labels.
- **Tests are weak oracles** ([wang-pradel-liu-2025](#wang-pradel-liu-2025)),
  and many valid review findings, such as design or maintainability issues,
  have no executable oracle at all.
- **Human labels are noisy**, and criteria drift
  ([shankar-2024](#shankar-2024)).
- **Gaming adapts.** A judge that becomes known can be targeted
  ([zhao-2025](#zhao-2025), [zheng-2024](#zheng-2024)). Rotation and canaries
  raise the cost, but do not prevent it.
- **Judges vary between runs and models change silently**
  ([jiang-2025](#jiang-2025)). Scores are tied to judge versions, which need
  periodic recalibration.
