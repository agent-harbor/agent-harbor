/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

export default function Methodology() {
  return (
    <section
      id="methodology"
      className="mb-12 bg-surface-container-low rounded-xl border border-outline-variant/10 shadow-[0px_20px_40px_rgba(0,0,0,0.2)]"
    >
      <div className="p-6 border-b border-outline-variant/10 flex items-center gap-3 bg-surface-container">
        <span className="material-symbols-outlined text-secondary">science</span>
        <h3 className="font-headline text-xl font-semibold">Methodology</h3>
      </div>
      <div className="p-8 space-y-6 text-on-surface-variant font-body text-sm leading-relaxed max-w-3xl">
        <p>
          Agent Harbor continuously tracks publicly available pricing pages, documentation, and
          changelogs from every major AI subscription provider. We cross-reference announced token
          limits, rate-limit windows, and feature tiers on a weekly cadence, flagging any change
          against the previous snapshot.
        </p>
        <p>
          Price-per-token estimates are derived by dividing the published monthly subscription cost
          by the stated token or message cap for that tier. Where providers quote usage in
          &ldquo;messages&rdquo; or &ldquo;requests&rdquo; rather than raw tokens, we apply a
          standardized conversion based on median prompt and completion lengths observed across
          public benchmarks.
        </p>
        <p>
          Geographic pricing is collected by querying each provider&rsquo;s checkout flow from
          multiple regions and converting to USD at the prevailing exchange rate on the day of
          collection. Variance figures reflect the spread between the lowest and highest regional
          price for the same plan.
        </p>
        <p>
          All data shown on this page is aggregated and anonymized. No individual user activity is
          included in the public metrics.
        </p>
        <div className="border-t border-outline-variant/10 pt-6 mt-6">
          <h4 className="font-headline text-base font-semibold text-on-surface mb-3">
            Compare your own usage
          </h4>
          <p>
            Agent Harbor users can opt in to see how their personal subscription usage compares to
            these benchmarks. Log in with your Agent Harbor account to overlay your own token
            consumption, session lengths, and cost-per-task against the aggregate data shown here.
            Your individual data is never shared publicly and is used only to generate your personal
            comparison view.
          </p>
        </div>
      </div>
    </section>
  );
}
