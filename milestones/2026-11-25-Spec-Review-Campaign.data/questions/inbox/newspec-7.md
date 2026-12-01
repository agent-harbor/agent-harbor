<!-- cspell:ignore ROSMCAT newspec -->

Priority: high (new specification)

# newspec-7. May the ReproOS catalog use Google Play (APKs via the user's account, or listing metadata)?

**Question.** For Android apps that are not open source, may the catalog download APKs from
Google Play with the user's own Google account through an unofficial Play client, or at least
read Play's public listing pages for metadata?

**Blocks.** reprobuild-pm `spec/ReproOS-Mobile-Catalog.md` § "Tier 5: Android apps" (the
sources table and its decision block). Serves ROSMCAT-AREQ1/AREQ2.

**Options.**

1. **No Play access (recommended).** APKs come from F-Droid, upstream releases, source builds and
   APKs the user pulls from their own phone; metadata from those sources. Consequence: no terms
   of service exposure; proprietary apps enter the catalog only as the user's own copies.
2. **Play metadata only,** scraped from public listing pages, no binaries. Consequence: richer
   search; depends on scraping Google can change or forbid at any time.
3. **Play binaries with the user's account.** Consequence: breaks Google Play's terms, risks
   suspension of the user's Google account, cannot obtain paid apps legitimately.

**Drafted wording (option 1):** "The catalog does not access Google Play. An app the user already
has from Play reaches the catalog only as an APK pulled from the user's own device."
