# Civilian trade cooperation review

Use this tool to ask how much interrupted trade could resume if willing
buyers and suppliers resolve outstanding barriers. It compares proposals you
supply. It cannot establish whether trade will prevent conflict, verify legal
eligibility or forecast GDP. No identity lookup, sanctions check, supplier
outreach or transaction is automated. Only `--full PROFILE` connects to Matrix.

Search [Canadian procurement notices](TENDERS.md) across goods and services with `scripts/ai-core cooperate --canadabuys --search "steel cables"`. Add `--pipeline` for earlier market signals or replace `--search` and its phrase with `--supplier AI-CORE/fixtures/services-supplier.json` for a fictional supplier screen. Only `--full PROFILE` opens Matrix.

## Live review with Codex

Ask Codex to “Run AI-CORE cooperate --full 2a on restoring food deliveries,
use public evidence, echo the room here and let me steer.” Replace `2a` with a
[saved profile](CODEX.md). Use one retained launcher per discussion. The shell
provides a write-enabled room and task feed. An active Codex coordinator
delegates research, checks sources and posts through the guided workflow.
The launcher alone starts no models and retrieves no market data.

Preview the brief first. The optional `--canadabuys` flag downloads public data even for previews. Choose **one** live command for the intended room.
Here four host slots include Codex and up to three delegates. Set the actual
capacity for your host.

```bash
scripts/ai-core cooperate --brief --topic "How could we restore food deliveries?"
scripts/ai-core cooperate --full 2a --host-slots 4 --topic "How could we restore food deliveries?"

scripts/ai-core cooperate --demo --brief
scripts/ai-core cooperate --full 2a --host-slots 4 --demo

# After preparing a local plan as described below
scripts/ai-core cooperate --plan "$work/plan.json" --brief
scripts/ai-core cooperate --full 2a --host-slots 4 --plan "$work/plan.json"
```

With just `--full 2a`, the team investigates civilian trade barriers using
public evidence. The demo uses fictional numbers. For a plan, check the
preview before authorizing discussion. Each eligible case exposes country
codes, sector, annual gap, restored quantity and value in cents, date and
currency. These may identify a deal and reveal its unit price. Keep sensitive
topics out of command arguments and use only information approved for the room.
The plan brief omits route IDs, evidence references, item names, unit labels,
held cases and zero volumes. If no case qualifies, launch stops before login.
The full offline `--json` report can contain private references.

Codex gives each assignment one case at a time. After cycling through the cases,
the team changes questions from causes to alternatives, verification and harms.
Ask for dated primary sources and challenge assumptions. The review uses a
snapshot taken at launch. Restart to apply changes to a plan or its review dates.

Follow [guided discussion](CODEX.md#guided-discussion) for archive readiness,
ticketed posts and live echo. In another terminal set `archive` to the JSONL
path printed at startup, then use the controls as needed.

```bash
scripts/ai-core --run "$archive" dashboard --watch
scripts/ai-core --run "$archive" steer "Which local suppliers could fill the gap?"
scripts/ai-core --run "$archive" stop
```

Steering restarts case rotation. The default close-time research package
includes the initial brief in `cooperation.json`. Protect it like the transcript.
Use `--recipient FINGERPRINT` to encrypt the package or `--no-package` to skip
export. The local ledger and transcript remain on disk.

## Try a fictional example

From the repository root with Python 3.10 or later, run either command.

```bash
scripts/ai-core cooperate --demo
scripts/ai-core cooperate --demo --json
```

The [example](fixtures/cooperation.json) uses synthetic quantities, prices,
review flags and references as of 2026-12-20. The country codes illustrate
trade directions only. They imply nothing about actual trade or relations.

The four routes show an annual gap of C$238,000. Three proposals could
restore C$133,250 under the assumptions. The fourth remains on hold because
the trade review is incomplete. On the lentil routes, Canada's proposed 55
tonnes and Australia's 25 tonnes bring total shipments from 100 to 180
tonnes. The largest supplier share falls from 60% to 52.8%. For tea the
single reported source still accounts for 100%. Unreported suppliers could
change both conclusions.

## Prepare a private scenario

Use a separate directory outside the checkout. Replace all sample proposals
with your authorized data. Leave a review flag false until the corresponding
review is documented. Never copy passwords, contracts or personal records
into the plan. Keep evidence in its original controlled location.

```bash
umask 077
work=$(mktemp -d "$HOME/ai-core-review.XXXXXXXX")
cp AI-CORE/fixtures/cooperation.json "$work/plan.json"
echo "$work"
# Edit the copy before running the following commands.
scripts/ai-core cooperate --plan "$work/plan.json"
scripts/ai-core cooperate --plan "$work/plan.json" --json > "$work/review.json"
```

The private file uses the local calendar date. Use one annual reporting
period and one currency across all proposals. Plans are bounded to 1 MiB
and 1–256 routes. Review the inputs for allocation errors before aggregating.

| Field | Interpretation |
| --- | --- |
| `currency`, `period` | CAD, USD, EUR or GBP and the literal `annual`. Convert prices yourself with a recorded rate and date. |
| `proposals` | Array of route objects. Each supplier country, buyer country and item combination occurs once. |
| `id`, `supplier`, `buyer` | Unique proposal ID and distinct three-letter uppercase country codes. The tool validates the format only. |
| `sector` | food, water, housing, education, health or environment |
| `item`, `unit` | Stable lowercase identifiers with consistent units and sector for each item. Use one spelling across all routes. |
| `previous`, `current` | Comparable earlier and recent annual quantities delivered, in whole units. |
| `demand`, `supply` | Additional units allocated exclusively to this route. Split shared demand and production capacity first. Reusing a buyer's full demand on multiple routes overstates the result. |
| `unit_price_cents` | Positive price per unit in hundredths of the chosen currency. Quantities and prices are integers up to one billion. |
| `buyer_consent`, `supplier_consent` | Both parties have consented to this assessment. |
| `identity_review`, `civilian_use`, `trade_review` | Operator declarations covering identities, intended use and transaction-specific review by a qualified person. The software cannot verify these declarations. |
| `evidence` | Short internal reference to the supporting records. Empty string holds the route. References are never opened. |
| `reviewed_on`, `valid_through` | Inclusive review window in YYYY-MM-DD format. Future and expired reviews are held. |

Missing fields, duplicate keys, repeated routes and malformed limits reject
the whole plan. A false flag, absent evidence reference or stale review
keeps a valid row visible as `hold` with zero proposed restoration.
A row with no available quantity is `no_volume`. A `candidate` is a
nonbinding estimate for further human review.

## Read the results

1. The gap is the positive difference between previous and current deliveries.
   The report values all gaps, including held ones, at the supplied prices.
2. For each candidate take the smallest of gap, additional demand and
   additional supply. Multiply by price once. The JSON money fields use cents.
3. Compare the largest supplier's fraction of units before and after for each
   buyer and item. A majority means above 50%. An increase is flagged
   separately. With no deliveries the share is unknown. These measures only
   describe the routes submitted.
4. Review what caused each interruption. Consider local alternatives, effects
   on smaller suppliers and whether the arrangement creates dependency.
   Track delivery, payment and benefits to both communities separately.

## Using the brief in a discussion

If a separate discussion is authorized, share only an approved, redacted
summary. Have admin identify the unresolved barrier, a peer check quantities
and independent evidence, and a second peer test displacement and dependence.
Supervisor should record dissent and unresolved questions. Hold any action
pending current independent review and explicit authorization from the parties.
