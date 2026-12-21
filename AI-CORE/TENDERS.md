# Discover procurement opportunities with AI-CORE cooperate

Start with an industry, product or service. No Matrix account is needed for
these read-only searches. Run from the repository root with Python 3.10+.

```bash
scripts/ai-core cooperate --canadabuys --search "steel plate" --search "tôle d'acier"
scripts/ai-core cooperate --canadabuys --search "translation services" --search "services de traduction" --pipeline
```

Each invocation reads one snapshot of the [CanadaBuys open notices CSV](https://canadabuys.canada.ca/opendata/pub/openTenderNotice-ouvertAvisAppelOffres.csv).
Search phrases stay local. Use up to 25 alternative phrases (80 characters
each). Matching ignores accents, capitalization and whitespace differences
in English and French titles and descriptions. Include synonyms and both
languages yourself. Check the excerpt for incidental references, existing
assets, removal work or subcontract scope. Any sector can be searched.
Coverage is limited to published CanadaBuys records. Private sales leads,
unpublished opportunities and other portals require separate research.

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
  value or expected sales. Up to 50 records appear, review first, then bid
  stage first within each group, then earliest deadline. Narrow large searches.
- The highest numeric amendment for a reference wins before filtering.
  Conflicting copies fail the scan. Missing or malformed closing times are
  skipped. Times use fixed UTC−05:00 year-round per the [official data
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
The input limit is 32 MiB and 10,000 rows. Keep private files outside Git.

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
