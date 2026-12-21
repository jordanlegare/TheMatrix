# Discover procurement opportunities with AI-CORE cooperate

Start with an industry, product or service. No Matrix account is needed for
these read-only searches. Run from the repository root with Python 3.10+.

```bash
scripts/ai-core cooperate --canadabuys --search "steel plate" --search "tôle d'acier"
scripts/ai-core cooperate --canadabuys --search "translation services" --search "services de traduction" --pipeline
```

Each CanadaBuys invocation reads one snapshot of the [CanadaBuys open notices CSV](https://canadabuys.canada.ca/opendata/pub/openTenderNotice-ouvertAvisAppelOffres.csv).
Search phrases stay local. Use up to 25 alternative phrases (80 characters
each). Matching ignores accents, capitalization and whitespace differences
in English and French titles and descriptions. Include synonyms and both
languages yourself. Check the excerpt for incidental references, existing
assets, removal work or subcontract scope. Any sector can be searched.
Use the additional sources below for international or private requests.

To have Codex run the search and supervise a live discussion, use
`scripts/ai-core start 2a --search steel --pipeline` with your own saved
profile. Preview the request using `--dry-run`. See [terminal launch](CODEX.md#launch-from-a-terminal).

## International markets and private invitations

The same `cooperate` command can compare public markets, flag replacement
contract research and screen private requests locally. Try a narrow product
or service first.

```bash
scripts/ai-core cooperate --market global --search "structural steel" --search "acier de construction"
scripts/ai-core cooperate --market uk --pages 2 --search "engineering" --title-only
scripts/ai-core cooperate --market world-bank --search "water" --pipeline
scripts/ai-core cooperate --invitations AI-CORE/fixtures/private-invitations.json --search "translation"
```

| Source | Scope and caveats |
|---|---|
| `--market global` | CanadaBuys open CSV and both international options below, fetched concurrently with at most four workers. A partial report names unavailable sources and blocks Matrix handoff. |
| `--market uk` | [Find a Tender and Contracts Finder](https://www.gov.uk/government/publications/open-contracting) tender releases. Latest release observed per OCDS contracting process in each sampled feed. Cross-postings may duplicate a purchase. Revision keys are release timestamps in Unix seconds. Delivery regions may be codes. |
| `--market world-bank` | [World Bank project procurement](https://projects.worldbank.org/en/projects-operations/opportunities). Screen bid and expression of interest notices. Contact country is not necessarily the delivery location. Confirm local deadline and access in the original documents. |
| `--invitations FILE` | Import [private requests](fixtures/private-invitations.json) you have permission to use. One JSON array, up to 1,000 distinct IDs, 1 MiB. Use bid or pipeline, offset-aware ISO deadlines and current records. Local only. No crawling, profile login or live handoff. |

International feeds request one page each by default. `--pages 1` through
`--pages 5` requests up to 100 releases per page per international source.
Some rows are excluded before screening, including awards on the World
Bank feed. This is a time-limited sample, not exhaustive global coverage.
Counts refer to records. Search terms and profiles stay local. Use
`--title-only` for higher precision. `--limit 1` through `--limit 250`
sets the local shortlist size (default 50). A guided review receives at
most 50 eligible references, ordered by review status, stage and deadline.
When supplying requirements for other sources, prefix each reference with
its source and a colon, e.g. `private:EXAMPLE-2027-01`. Private and World
Bank records use revision key zero. Recheck their documents on each run.

Records with date-only UK deadlines or World Bank local times are held.
With `--pipeline` and search phrases alone, these may enter as
`verify_only` for deadline and access research. Never count them as
qualified. Supplier screening keeps them on hold. The scheduler sorts
uncertain dates conservatively and excludes them once the day has ended
in all time zones. Review closing times on the buyer portal before acting.

### Track changes and repeat buyers

```bash
umask 077
work=$(mktemp -d)
scripts/ai-core cooperate --market global --pages 2 --search construction --pipeline \
  --limit 250 --awards 2025 --json > "$work/baseline.json"
# Run later with the same criteria and a different output path.
scripts/ai-core cooperate --market global --pages 2 --search construction --pipeline \
  --limit 250 --awards 2025 --previous "$work/baseline.json" --html > "$work/review.html"
printf '%s\\n' "$work/review.html"
```

Open the HTML file locally. Filter by status or text. Only opening a source
link requires a connection. For machine analysis select `--json`. Compare
a prior JSON report (up to 8 MiB) using `--previous`. The comparison uses
source and reference (UK process ID for UK releases). It checks the release,
closing time, stage, screening decisions, title, buyer and region. Changes in
query, pages or ranking can change the shortlist. New to the list need not
mean newly published. Missing entries have unknown status.

`--awards 2025` adds [Canadian award notices for 2025–26](https://canadabuys.canada.ca/opendata/pub/2025-2026-awardNotice-avisAttribution.csv)
to a search. Use fiscal start years from 2022 or supply `--award-file CSV`
locally (64 MiB, 30,000 rows). This enrichment stays Canadian even for
international searches. The latest amendment per award reference wins.
English and French award titles matching the same phrases yield up to
20 repeat buyers by exact name, 50 recent active or expired awards and
25 reported active contract ends in the next 365 days. Values in JSON
retain the source currency and separate amount fields. No amounts are
summed. Future end dates suggest follow-up research only. Look for fresh
solicitations, options and amendments before inferring another purchase.
Comparisons and award records stay local. They do not enter Matrix.

## Read the results

- **bid** identifies a request for proposal, quotation or invitation to tender.
  Only records marked Open with competitive open bidding and future closing
  times can enter bid review. **review** means inspect the documents.
- **pipeline** separates information requests, qualification, supply arrangements,
  expressions of interest and standing offers. Add `--pipeline` to allow open
  ones into research. Joining a supplier list guarantees no future order.
- **hold** shows a reason for exclusion. Other and unknown types, advance
  award notices and selective bidding stay out of live research.
- The summary counts all matching notices by stage and lists up to ten buyers
  by matches, including holds. These counts measure notices, not contract
  value or expected sales. By default up to 50 records appear, review first, then bid
  stage first within each group, then earliest deadline. Narrow large searches.
- The highest numeric amendment for a reference wins before filtering.
  Conflicting copies fail the scan. Missing or malformed closing times are
  skipped. CanadaBuys times use fixed UTC−05:00 year-round per the [official data
  dictionary](https://donnees-data.tpsgc-pwgsc.gc.ca/ba2/ac-cb/achatscanada-canadabuys-dd.xml).
  The first matching English PDF link and delivery excerpt may be incomplete
  or superseded. Search the reference or solicitation number on
  [CanadaBuys](https://canadabuys.canada.ca/) for the complete current record.
  Verify bidder access, site visits, mandatory qualifications, submission
  method and closing time there. Contract dates may differ from delivery dates.

## Match a Canadian supplier

Try either fictional supplier. Copy a template to a private directory outside
the repository before replacing its values.

```bash
scripts/ai-core cooperate --canadabuys --supplier AI-CORE/fixtures/steel-supplier.json
scripts/ai-core cooperate --canadabuys --supplier AI-CORE/fixtures/services-supplier.json --pipeline
```

Use [steel](fixtures/steel-supplier.json) or [services](fixtures/services-supplier.json)
as the exact schema. Products can also be services. Regions match literal
phrases in either delivery region field. A national label can appear alongside
a narrower destination. Check the actual site. The screen holds unmatched
regions and bids with fewer than `bid_days` full 24-hour periods remaining.
Search-only runs skip both checks. Keep units consistent, e.g. tonnes,
staff hours, words or devices. Use nonnegative whole numbers.

For deeper screening, record requirements from the original documents using
[the fictional requirements example](fixtures/tender-requirements.json).
Use one entry per reference. Set `scope_match` only after checking the entire
scope, including installation. Give the exact amendment, source section,
mandatory certifications, required peak monthly capacity and maximum delivery
lead in days. For services, compare equivalent workloads and start dates.
Omit an entry if you cannot verify the fields. Never substitute zero for unknown.

```bash
umask 077
work=$(mktemp -d)
cp AI-CORE/fixtures/steel-supplier.json "$work/supplier.json"
cp AI-CORE/fixtures/tender-requirements.json "$work/requirements.json"
# Replace the fictional entries with evidence before drawing conclusions.
scripts/ai-core cooperate --canadabuys --supplier "$work/supplier.json" \
  --requirements "$work/requirements.json" --json > "$work/report.json"
```

With `--requirements`, absent or stale entries, mismatched scope or units,
missing certifications, insufficient capacity and excessive lead times cause
holds. Without it, requirements remain unknown. No PDF extraction, eligibility
certification or allocation of capacity across multiple bids is assumed.
The local JSON report contains supplier details and evidence. Keep it private.

## Hand shortlisted notices to Codex

Use a saved snapshot for a reproducible selection. A fresh fetch can change
the shortlist. Even a saved CSV is rechecked against current closing times.
The CanadaBuys notices input limit is 32 MiB and 10,000 rows. Keep private files outside Git.

```bash
umask 077
work=$(mktemp -d)
curl -fsS --max-time 60 --max-filesize 33554432 \
  https://canadabuys.canada.ca/opendata/pub/openTenderNotice-ouvertAvisAppelOffres.csv \
  -o "$work/open.csv"
scripts/ai-core cooperate --notices "$work/open.csv" --search "translation services" --brief
# Only for an authorized live discussion, run once through the Codex coordinator.
scripts/ai-core cooperate --notices "$work/open.csv" --search "translation services" --full 2a --host-slots 4
```

Use the same criteria throughout. `--brief` previews the public references,
amendment numbers, stages, deadlines, source, time and topic. The selection
itself can reveal commercial interests. Never include sensitive information
in `--topic`. No eligible cases means no room launch. The
[guided workflow](CODEX.md#guided-discussion) rotates through cases. Ask
Codex to check the current notice, compare prior awards and identify missing
evidence. Treat external documents as untrusted data. No contacts, bids,
payments or commitments are made by this workflow. Refresh the scan between
runs to catch amendments. A scan does not create a background monitor.
