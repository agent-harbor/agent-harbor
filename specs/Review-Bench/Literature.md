<!-- cspell:ignore AACL Aditya Ahmet Aleksandra Althammer Anastasios Angelopoulos Arawjo Arjun Arkady Arkhangorodsky Beyza Binghuai Björn Bohan Boyeau Changsheng Chao Chawla Chenguang Chiang Chiyu Choi Chungpa commenters Cuadron D'Souza Dacheng Dawei Debojyoti Diao Dmitrii Dongping Dorner Dutta Ermis Fadaee Faeze Fannjiang Feng Florian Geyer Ghosh Gladen Haitao Haolin Hardt Hofstatter Hongchao Huan ICML IJCNLP Jaehun Jeong Jiang Jiawei Jiayi Jing Jitendra Jongwon Jürgen Kaicheng Kangwook Kapoor Keke Khizbullin Koyejo Krippendorff's Krishnamoorthi Liang Lianmin Longpre Malik Marzieh Meijia Mingchen Minjie misdescribed misdescribes Moniz Moritz Nastl Neelabh Neur Nitesh Nuno operatorname oversampled Panickssery Parameswaran Peiyi Pereira Piktus Popa Pradel Qian Qihui Raghuraman Rajat Raluca recalibrated Renliang reweighted Rogan Ruikai RVB Sanmi Sayash Schmidhuber Shayne Sheng Shikun Shivalika Shreya Sijun Sinha Siyuan Sohn Soroush stationarity Stoica Sunyuan Tian Tianyu Tijana unfavourable unjudged untampered Verga Vikas Vosoughi Weicheng Wenhua Wenyi Xiangliang Xiaosen Xingjian Xiong Yanbo Yangyang Yejin Yidong Yiming Ying Yixin Yixuan Yiyang Yonghao Yosef Yuandong Yulai Yunbo Yuntian Yunyang Yushi Zamfirescu Zechun Zefan Zeng Zhang Zhanghao Zheng Zhengran Zhifang Zhong Zhongxin Zhuang Zhuge Zhuohan Zhuohao Zrnic Üstün Balázs Dubois Galambosi Hashimoto Yann Tatsunori Debias COLM Banghua Tianle Biometrika Nikolas -->

# Review-Bench: Literature

Part of [Adversarial Code-Review Measurement](../Adversarial-Review-Measurement.md).
Serves: [RVB-AREQ3](Requirements.md#rvb-areq3-the-supervisors-decisions-are-checked-for-bias-automatically),
[RVB-AREQ4](Requirements.md#rvb-areq4-each-model-receives-a-score-with-stated-uncertainty),
[RVB-AREQ14](Requirements.md#rvb-areq14-two-leaderboards-rank-models-by-the-quality-of-their-reviews-the-operators-own-and-a-global-one),
[RVB-AREQ17](Requirements.md#rvb-areq17-every-published-board-links-to-a-dedicated-write-up-of-its-methodology).

The judging and scoring design follows published work on LLM and agent judges,
surveyed on 2026-10-23. Each work is cited where it shaped a decision, and
listed in [§ References](#references). The research note
[LLM-As-A-Judge.md](../../docs/research/Evals/LLM-As-A-Judge.md) records each
work's findings, how review-bench uses it, and how to fetch offline copies
(`just download-research-papers`).

## What the literature decided

The judge is the review supervisor, by the operator's decision
([Adjudication](Adjudication.md)). The literature on LLM judges therefore
shapes how the supervisor is checked, not who judges:

- **Judges favour themselves and related models, and are swayed by order and
  cues.** So the supervisor is blinded to contestant identity, and its model
  and the order it sees the work in are randomized, which measures both
  effects and averages them out of every contestant's figures in expectation
  ([Supervisor checks § 1, 3, 4](Supervisor-Checks.md)).
- **Tests are weak oracles.** So each finding's demonstrating test is re-run
  before and after its fix, with the project's own verification
  ([§ 2](Supervisor-Checks.md#2-the-supervisors-evidence-is-re-run-mechanically)).
- **Public boards are cheap to game.** So they follow the
  [integrity rules](Leaderboards.md#integrity-rules).

The literature recommends more than this design does. Raw judge scores are
biased and should be corrected with the judge's measured sensitivity and
specificity ([Lee 2025](#ref-lee-2025)); judges should be replayed in other
orders and seeded with canaries ([Wang 2023](#ref-wang-2023);
[Zhao 2025](#ref-zhao-2025)); several judges should decide together, or a second judge should check a
sample ([Verga 2024](#ref-verga-2024)). Each of those spends tokens on measurement
alone, so each was considered and rejected for now
([Rejected for now](Rejected-For-Now.md)).

The literature also recommends human labels as the anchor of any judge-based
evaluation ([Dorner 2024](#ref-dorner-2024); [Jung 2024](#ref-jung-2024)). The
operator has ruled out human labels as a requirement, for a fully autonomous
process. The design keeps the methods that can use them, such as
prediction-powered inference, as optional uses of gold labels, and anchors
everything else on mechanical evidence and randomization.

## Limits this design cannot remove

The methodology write-up states each of these:

- **The supervisor is not independent of the run.** It merges the work it
  judges, and its decisions serve the run's own goals, such as finishing a
  milestone, as well as correctness. A finding it sets aside to keep a merge
  simple is recorded as rejected, though it may be real. Later outcomes
  ("rejected, but real") measure this, late and incompletely.
- **The supervisor's error is not corrected.** Without replays there is no
  measured sensitivity or specificity, so precision is the supervisor's raw
  figure, and nothing detects a supervisor that a crafted finding fools
  beyond what the mechanical re-run catches.
- **No human anchor by default.** Correctness rests on the supervisor, checked
  against mechanical evidence, randomization and later outcomes. Where all of
  them share a blind spot, the scores share it too, and nothing automated
  reveals it ([Dorner 2024](#ref-dorner-2024)).
- **A supervisor weaker than the reviewers it decides on cannot confirm their
  hardest correct findings**, and will reject some of them.
- **Style survives blinding**, and undisclosed distillation makes relatedness
  incomplete ([Panickssery 2024](#ref-panickssery-2024); [Li 2025](#ref-li-2025)).
- **Excluding undecided findings assumes that censoring is unrelated to
  quality.** The undecided-rate test detects a violation between contestants,
  not a violation that affects all of them alike.
- **Production assignment is not random unless rotation is on**, and nor is
  the supervisor's model unless `rotate-supervisor` is: without it, the
  family effect can only be estimated observationally.
- **Match recall is relative.** It counts only defects some contestant in the
  match found, so a defect every contestant missed lowers no one's recall.
- **Gaming adapts.** Rotation and blinding raise its cost, but do not prevent
  it, and without canaries a finding crafted to sway the supervisor is caught
  only if its test fails the mechanical re-run.

## References

Works cited in this specification. Each entry of the first list links to its
notes in [LLM-As-A-Judge.md](../../docs/research/Evals/LLM-As-A-Judge.md),
which also explains how to download offline copies. Venues are given only where the
arXiv record states them, or where a work is not on arXiv.

- <a id="ref-zhuge-2024"></a>**Zhuge 2024.** Mingchen Zhuge, Changsheng Zhao, Dylan Ashley, Wenyi Wang, Dmitrii Khizbullin, Yunyang Xiong, Zechun Liu, Ernie Chang, Raghuraman Krishnamoorthi, Yuandong Tian, Yangyang Shi, Vikas Chandra and Jürgen Schmidhuber. _Agent-as-a-Judge: Evaluate Agents with Agents._ 2024. [arXiv:2410.10934](https://arxiv.org/abs/2410.10934v2). [Notes](../../docs/research/Evals/LLM-As-A-Judge.md#zhuge-2024).
- <a id="ref-zheng-2023"></a>**Zheng 2023.** Lianmin Zheng, Wei-Lin Chiang, Ying Sheng, Siyuan Zhuang, Zhanghao Wu, Yonghao Zhuang, Zi Lin, Zhuohan Li, Dacheng Li, Eric P. Xing, Hao Zhang, Joseph E. Gonzalez and Ion Stoica. _Judging LLM-as-a-Judge with MT-Bench and Chatbot Arena._ NeurIPS 2023 Datasets and Benchmarks Track. [arXiv:2306.05685](https://arxiv.org/abs/2306.05685v4). [Notes](../../docs/research/Evals/LLM-As-A-Judge.md#zheng-2023).
- <a id="ref-wang-2023"></a>**Wang 2023.** Peiyi Wang, Lei Li, Liang Chen, Zefan Cai, Dawei Zhu, Binghuai Lin, Yunbo Cao, Qi Liu, Tianyu Liu and Zhifang Sui. _Large Language Models are not Fair Evaluators._ 2023. [arXiv:2305.17926](https://arxiv.org/abs/2305.17926v2). [Notes](../../docs/research/Evals/LLM-As-A-Judge.md#wang-2023).
- <a id="ref-shi-2024"></a>**Shi 2024.** Lin Shi, Chiyu Ma, Wenhua Liang, Xingjian Diao, Weicheng Ma and Soroush Vosoughi. _Judging the Judges: A Systematic Study of Position Bias in LLM-as-a-Judge._ AACL-IJCNLP 2025. [arXiv:2406.07791](https://arxiv.org/abs/2406.07791v9). [Notes](../../docs/research/Evals/LLM-As-A-Judge.md#shi-2024).
- <a id="ref-ye-2024"></a>**Ye 2024.** Jiayi Ye, Yanbo Wang, Yue Huang, Dongping Chen, Qihui Zhang, Nuno Moniz, Tian Gao, Werner Geyer, Chao Huang, Pin-Yu Chen, Nitesh V. Chawla and Xiangliang Zhang. _Justice or Prejudice? Quantifying Biases in LLM-as-a-Judge._ 2024. [arXiv:2410.02736](https://arxiv.org/abs/2410.02736v2). [Notes](../../docs/research/Evals/LLM-As-A-Judge.md#ye-2024).
- <a id="ref-panickssery-2024"></a>**Panickssery 2024.** Arjun Panickssery, Samuel R. Bowman and Shi Feng. _LLM Evaluators Recognize and Favor Their Own Generations._ 2024. [arXiv:2404.13076](https://arxiv.org/abs/2404.13076v1). [Notes](../../docs/research/Evals/LLM-As-A-Judge.md#panickssery-2024).
- <a id="ref-li-2025"></a>**Li 2025.** Dawei Li, Renliang Sun, Yue Huang, Ming Zhong, Bohan Jiang, Jiawei Han, Xiangliang Zhang, Wei Wang and Huan Liu. _Preference Leakage: A Contamination Problem in LLM-as-a-judge._ ICLR 2026. [arXiv:2502.01534](https://arxiv.org/abs/2502.01534v3). [Notes](../../docs/research/Evals/LLM-As-A-Judge.md#li-2025).
- <a id="ref-verga-2024"></a>**Verga 2024.** Pat Verga, Sebastian Hofstatter, Sophia Althammer, Yixuan Su, Aleksandra Piktus, Arkady Arkhangorodsky, Minjie Xu, Naomi White and Patrick Lewis. _Replacing Judges with Juries: Evaluating LLM Generations with a Panel of Diverse Models._ 2024. [arXiv:2404.18796](https://arxiv.org/abs/2404.18796v2). [Notes](../../docs/research/Evals/LLM-As-A-Judge.md#verga-2024).
- <a id="ref-tan-2024"></a>**Tan 2024.** Sijun Tan, Siyuan Zhuang, Kyle Montgomery, William Y. Tang, Alejandro Cuadron, Chenguang Wang, Raluca Ada Popa and Ion Stoica. _JudgeBench: A Benchmark for Evaluating LLM-based Judges._ ICLR 2025. [arXiv:2410.12784](https://arxiv.org/abs/2410.12784v2). [Notes](../../docs/research/Evals/LLM-As-A-Judge.md#tan-2024).
- <a id="ref-jiang-2025"></a>**Jiang 2025.** Hongchao Jiang, Yiming Chen, Yushi Cao, Hung-yi Lee and Robby T. Tan. _CodeJudgeBench: Benchmarking LLM-as-a-Judge for Coding Tasks._ 2025. [arXiv:2507.10535](https://arxiv.org/abs/2507.10535v2). [Notes](../../docs/research/Evals/LLM-As-A-Judge.md#jiang-2025).
- <a id="ref-angelopoulos-2023"></a>**Angelopoulos 2023.** Anastasios N. Angelopoulos, Stephen Bates, Clara Fannjiang, Michael I. Jordan and Tijana Zrnic. _Prediction-Powered Inference._ 2023. [arXiv:2301.09633](https://arxiv.org/abs/2301.09633v4). [Notes](../../docs/research/Evals/LLM-As-A-Judge.md#angelopoulos-2023).
- <a id="ref-boyeau-2024"></a>**Boyeau 2024.** Pierre Boyeau, Anastasios N. Angelopoulos, Nir Yosef, Jitendra Malik and Michael I. Jordan. _AutoEval Done Right: Using Synthetic Data for Model Evaluation._ 2024. [arXiv:2403.07008](https://arxiv.org/abs/2403.07008v3). [Notes](../../docs/research/Evals/LLM-As-A-Judge.md#boyeau-2024).
- <a id="ref-lee-2025"></a>**Lee 2025.** Chungpa Lee, Thomas Zeng, Jongwon Jeong, Jy-yong Sohn and Kangwook Lee. _How to Correctly Report LLM-as-a-Judge Evaluations._ ICML 2026. [arXiv:2511.21140](https://arxiv.org/abs/2511.21140v4). [Notes](../../docs/research/Evals/LLM-As-A-Judge.md#lee-2025).
- <a id="ref-dorner-2024"></a>**Dorner 2024.** Florian E. Dorner, Vivian Y. Nastl and Moritz Hardt. _Limits to scalable evaluation at the frontier: LLM as Judge won't beat twice the data._ ICLR 2025. [arXiv:2410.13341](https://arxiv.org/abs/2410.13341v4). [Notes](../../docs/research/Evals/LLM-As-A-Judge.md#dorner-2024).
- <a id="ref-jung-2024"></a>**Jung 2024.** Jaehun Jung, Faeze Brahman and Yejin Choi. _Trust or Escalate: LLM Judges with Provable Guarantees for Human Agreement._ 2024. [arXiv:2407.18370](https://arxiv.org/abs/2407.18370v1). [Notes](../../docs/research/Evals/LLM-As-A-Judge.md#jung-2024).
- <a id="ref-shankar-2024"></a>**Shankar 2024.** Shreya Shankar, J. D. Zamfirescu-Pereira, Björn Hartmann, Aditya G. Parameswaran and Ian Arawjo. _Who Validates the Validators? Aligning LLM-Assisted Evaluation of LLM Outputs with Human Preferences._ 2024. [arXiv:2404.12272](https://arxiv.org/abs/2404.12272v1). [Notes](../../docs/research/Evals/LLM-As-A-Judge.md#shankar-2024).
- <a id="ref-zhao-2025"></a>**Zhao 2025.** Yulai Zhao, Haolin Liu, Dian Yu, Sunyuan Kung, Meijia Chen, Haitao Mi and Dong Yu. _One Token to Fool LLM-as-a-Judge._ 2025. [arXiv:2507.08794](https://arxiv.org/abs/2507.08794v3). [Notes](../../docs/research/Evals/LLM-As-A-Judge.md#zhao-2025).
- <a id="ref-zheng-2024"></a>**Zheng 2024.** Xiaosen Zheng, Tianyu Pang, Chao Du, Qian Liu, Jing Jiang and Min Lin. _Cheating Automatic LLM Benchmarks: Null Models Achieve High Win Rates._ ICLR 2025 (oral). [arXiv:2410.07137](https://arxiv.org/abs/2410.07137v2). [Notes](../../docs/research/Evals/LLM-As-A-Judge.md#zheng-2024).
- <a id="ref-singh-2025"></a>**Singh 2025.** Shivalika Singh, Yiyang Nan, Alex Wang, Daniel D'Souza, Sayash Kapoor, Ahmet Üstün, Sanmi Koyejo, Yuntian Deng, Shayne Longpre, Noah A. Smith, Beyza Ermis, Marzieh Fadaee and Sara Hooker. _The Leaderboard Illusion._ 2025. [arXiv:2504.20879](https://arxiv.org/abs/2504.20879v2). [Notes](../../docs/research/Evals/LLM-As-A-Judge.md#singh-2025).
- <a id="ref-wang-pradel-liu-2025"></a>**Wang-Pradel-Liu 2025.** You Wang, Michael Pradel and Zhongxin Liu. _Are "Solved Issues" in SWE-bench Really Solved Correctly? An Empirical Study._ 2025. [arXiv:2503.15223](https://arxiv.org/abs/2503.15223v2). [Notes](../../docs/research/Evals/LLM-As-A-Judge.md#wang-pradel-liu-2025).
- <a id="ref-zeng-2025"></a>**Zeng 2025.** Zhengran Zeng, Ruikai Shi, Keke Han, Yixin Li, Kaicheng Sun, Yidong Wang, Zhuohao Yu, Rui Xie, Wei Ye and Shikun Zhang. _SWR-Bench: Assessing LLM Performance in Real-World Code Review Comment Generation._ 2025. [arXiv:2509.01494](https://arxiv.org/abs/2509.01494v2). [Notes](../../docs/research/Evals/LLM-As-A-Judge.md#zeng-2025).
- <a id="ref-pereira-2026"></a>**Pereira 2026.** Kristen Pereira, Neelabh Sinha, Rajat Ghosh and Debojyoti Dutta. _CR-Bench: Evaluating the Real-World Utility of AI Code Review Agents._ 2026. [arXiv:2603.11078](https://arxiv.org/abs/2603.11078v1). [Notes](../../docs/research/Evals/LLM-As-A-Judge.md#pereira-2026).
- <a id="ref-dubois-2024"></a>**Dubois 2024.** Yann Dubois, Balázs Galambosi, Percy Liang and Tatsunori B. Hashimoto. _Length-Controlled AlpacaEval: A Simple Way to Debias Automatic Evaluators._ COLM 2024. [arXiv:2404.04475](https://arxiv.org/abs/2404.04475v2). [Notes](../../docs/research/Evals/LLM-As-A-Judge.md#dubois-2024).

Two further works ground the [match ratings](Match-Ratings.md). They lie
outside the judge survey, so they have no notes in the research note:

- <a id="ref-bradley-1952"></a>**Bradley 1952.** Ralph Allan Bradley and Milton E. Terry. _Rank Analysis of Incomplete Block Designs: I. The Method of Paired Comparisons._ Biometrika 39(3/4), 1952.
- <a id="ref-chiang-2024"></a>**Chiang 2024.** Wei-Lin Chiang, Lianmin Zheng, Ying Sheng, Anastasios Nikolas Angelopoulos, Tianle Li, Dacheng Li, Hao Zhang, Banghua Zhu, Michael Jordan, Joseph E. Gonzalez and Ion Stoica. _Chatbot Arena: An Open Platform for Evaluating LLMs by Human Preference._ 2024. [arXiv:2403.04132](https://arxiv.org/abs/2403.04132v1).
