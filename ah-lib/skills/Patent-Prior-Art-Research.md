---
name: patent-prior-art-research
description: Screen an invention or draft patent claim against patent and non-patent literature. Use for invention disclosures, novelty and inventive-step research, and claim charts with a reproducible search record.
---

# Patent Prior Art Research

<!-- cspell:words USPTO Espacenet PATENTSCOPE inventorship -->

Read the governing technical specification and available implementation evidence. Identify the technical problem, the mechanism that solves it, and the observable effect. Produce a search record and a decision brief grounded in the closest references.

## Define the search

- Record the question, subject matter, jurisdictions, candidate effective filing dates, evidence available, and search date. If priority is unknown, record that and use the research date as the interim search boundary. Keep potentially relevant earlier-filed, later-published applications visible for jurisdiction-specific review.
- Write a broad version of each candidate and at least one narrower version expressing the functional interaction. Give each element a stable identifier. Record variants and the written support for them. Mark implementation evidence, specified behavior and researcher proposals explicitly.
- Keep the invention disclosure and full claim chart in the authorized private workspace. Check the destination before sending searches or assigning research. Use public terminology and isolated, generic features in outside queries when the combination is confidential. A private disclosure enters an external service only under the operator's authorization for that destination.
- Build a vocabulary for each element, including older language, alternate implementations, analogous fields and measurable effects. Search the combination as well as subsystems and the interfaces between them.

## Search patents and other prior art

1. **Find seeds.** Start with keyword families and synonyms, plus known product, paper, inventor and assignee names. Search titles and abstracts to find terminology, then search claims and descriptions for narrowly defined mechanisms. Record exact query syntax and fields. Google Patents is an entry point. Use available primary collections and jurisdictional registers to verify material results. [USPTO Patent Public Search](https://www.uspto.gov/patents/search/patent-public-search) · [Espacenet](https://www.epo.org/en/searching-for-patents/technical/espacenet) · [WIPO PATENTSCOPE](https://www.wipo.int/en/web/patentscope/)
2. **Follow classifications and families.** Take CPC and IPC codes from the closest references and confirm their scope. Search the relevant groups alone and with mechanism terms. Follow forward and backward citations, inventor and assignee links, related filings and national family members. Use family representatives to avoid counting the same disclosure repeatedly. Preserve material differences in claims or descriptions by office and version. [CPC scheme](https://www.cooperativepatentclassification.org/cpcSchemeAndDefinitions) · [USPTO patent tools and Global Dossier](https://www.uspto.gov/patents/basics/online-patent-tools)
3. **Search non-patent literature.** Include research and standards, manuals and release notes, public talks and demos, code and version history, and analogous technical systems. Search terminology learned from predecessors and trace citation chains in both directions. Use originals or archived copies for dated disclosures. Use translated terms where foreign-language collections are material and identify passages read through machine translation.
4. **Read the closest originals.** Record the precise text location, claim, paragraph, figure or source revision for each important feature. Distinguish what a patent discloses in its description from what its claims recite. Confirm publication, filing and claimed priority separately. A commit timestamp alone gives no first-public-access date. Record the evidence that supports public availability and leave unresolved dates qualified.
5. **Repeat from the strongest references.** Pass each material remaining distinction through another search using new terminology, classifications, citations or analogous fields. Document inaccessible collections and any public substitutes. Record when a search lane stops producing materially closer references and what could still change the result. A coverage statement describes the work performed and its limits, including unpublished applications and unavailable records.

## Test each claim and challenge the conclusion

Use a chart with one row per element and columns for disclosure support, each closest reference, and the remaining technical distinction. Record express disclosure, a supported inherent disclosure, an inference, or a gap. Give the supporting passage for each positive mapping. For a potential novelty objection, identify a single reference that teaches every element in the claimed relationship. For inventive step or obviousness, explain why a skilled person would combine particular teachings and whether the technical result would be predictable. Evaluate the contribution of the interaction, including the best counterargument. [USPTO novelty analysis](https://www.uspto.gov/web/offices/pac/mpep/s2131.html) · [USPTO obviousness analysis](https://www.uspto.gov/web/offices/pac/mpep/s2143.html) · [EPO combination case law](https://www.epo.org/en/legal/case-law/2025/clr_i_d_9_3_1.html)

Check enablement, eligibility, first public disclosure, and inventorship as separate questions where relevant. Report freedom to operate as a distinct scope that requires current enforceable claims and jurisdictional status. Route filing and entitlement decisions to the operator and qualified counsel with the supporting record. [EPO software guidance](https://www.epo.org/en/legal/guidelines-epc/2026/g_ii_3_6.html) · [EPO sufficiency guidance](https://www.epo.org/en/legal/guidelines-epc/2026/f_iii_1.html) · [USPTO enablement guidance](https://www.uspto.gov/web/offices/pac/mpep/s2164.html)

For a substantial search, have an independent reviewer apply the [research review prompt](../workflows/research-review.md) to the claim chart and search log. Keep the review and its queries within the same confidentiality boundaries as the search. Ask the reviewer to try to find one complete disclosure, identify the strongest case for combining references, verify dates and element mappings, and check for terminology, classification or non-patent gaps. A team can assign patent classification, citation and family research, and non-patent literature as independent lanes when its execution policy allows delegation. Use the same claim element identifiers and evidence standard across lanes.

## Deliver the search record

- **Search and coverage log** with provider, exact query and filters, date, results reviewed where known, useful seed references, and any access limits.
- **Reference record** with canonical link, stable identifier, family and specific publication, priority and public dates, provenance and exact passages. Keep material adverse references even when claim scope changes.
- **Claim chart** with evidence for each element, plausible combinations, unmapped elements, and a technical effect that a working example or test can support.
- **Decision brief** with the candidate worth pursuing, its closest obstacle, why the remaining distinction might matter, and authorized work to close the evidence gaps. Use calibrated findings such as “no reviewed reference disclosed all elements” with the search scope and date.
