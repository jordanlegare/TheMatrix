"""Civilian trade scenarios and minimized briefs for guided Matrix reviews."""
import json
from collections import Counter
from datetime import date
from pathlib import Path
import re
import signal

from ledger import check

DEMO = Path(__file__).parent / "fixtures" / "cooperation.json"
MAX_BYTES = 1024 * 1024
SECTORS = ("food", "water", "housing", "education", "health", "environment")
CHECKS = ("buyer_consent", "supplier_consent", "identity_review", "civilian_use",
          "trade_review")
FIELDS = {"id", "buyer", "supplier", "sector", "item", "unit", "previous",
          "current", "demand", "supply", "unit_price_cents", "evidence",
          "reviewed_on", "valid_through", *CHECKS}


def unique(pairs):
    obj = {}
    for key, value in pairs:
        check(key not in obj, "Duplicate JSON key")
        obj[key] = value
    return obj


def read_plan(path):
    check(path.is_file(), "Expected a regular plan file")
    with path.open("rb") as source:
        raw = source.read(MAX_BYTES + 1)
    check(len(raw) <= MAX_BYTES, "Plan exceeds 1 MiB")
    try:
        return json.loads(raw.decode("utf-8"), object_pairs_hook=unique)
    except (UnicodeError, json.JSONDecodeError, RecursionError):
        raise ValueError("Expected valid UTF-8 JSON") from None


def valid_day(value):
    check(isinstance(value, str) and re.fullmatch(r"[0-9]{4}-[0-9]{2}-[0-9]{2}", value),
          "Expected YYYY-MM-DD")
    return date.fromisoformat(value)


def validate(row, index):
    prefix = f"Proposal {index}"
    check(isinstance(row, dict) and set(row) == FIELDS, prefix + " has missing or extra fields")
    for field in ("id", "item", "unit"):
        check(isinstance(row[field], str) and re.fullmatch(r"[A-Za-z0-9][A-Za-z0-9_-]{0,63}", row[field]),
              prefix + " has invalid " + field)
    for field in ("buyer", "supplier"):
        check(isinstance(row[field], str) and re.fullmatch("[A-Z]{3}", row[field]),
              prefix + " needs three-letter country codes")
    check(row["item"].islower() and row["unit"].islower(), prefix + " needs lowercase item and unit")
    check(row["buyer"] != row["supplier"], prefix + " must be cross-border")
    check(row["sector"] in SECTORS, prefix + " needs a supported civilian sector")
    for field in ("previous", "current", "demand", "supply", "unit_price_cents"):
        check(type(row[field]) is int and 0 <= row[field] <= 10**9,
              prefix + " needs a nonnegative integer for " + field)
    check(row["unit_price_cents"] > 0, prefix + " needs a positive price")
    for field in CHECKS:
        check(type(row[field]) is bool, prefix + " needs a boolean for " + field)
    evidence = row["evidence"]
    check(isinstance(evidence, str) and (not evidence or
          re.fullmatch(r"[A-Za-z0-9][A-Za-z0-9._/-]{0,127}", evidence)),
          prefix + " needs a local evidence reference")
    start, end = valid_day(row["reviewed_on"]), valid_day(row["valid_through"])
    check(start <= end, prefix + " has inverted review dates")
    return start, end


def analyse(plan, as_of):
    check(isinstance(plan, dict) and set(plan) == {"currency", "period", "proposals"},
          "Expected currency, period and proposals")
    check(plan["currency"] in ("CAD", "USD", "EUR", "GBP"), "Use one supported currency")
    check(plan["period"] == "annual", "Normalize all flows to annual quantities")
    rows = plan["proposals"]
    check(isinstance(rows, list) and 1 <= len(rows) <= 256, "Expected 1–256 proposals")
    ids, routes, items = set(), set(), {}
    proposals = []
    groups = {}
    for index, row in enumerate(rows, 1):
        start, end = validate(row, index)
        buyer, supplier, item = row["buyer"], row["supplier"], row["item"]
        route = buyer, supplier, item
        check(row["id"] not in ids and route not in routes, "Duplicate proposal ID or route/item")
        ids.add(row["id"])
        routes.add(route)
        spec = row["unit"], row["sector"]
        check(items.setdefault(item, spec) == spec, "Inconsistent unit or sector for item")
        gap = max(0, row["previous"] - row["current"])
        holds = [field for field in CHECKS if not row[field]]
        if not row["evidence"]:
            holds.append("missing_evidence")
        if not start <= as_of <= end:
            holds.append("review_out_of_date")
        quantity = 0 if holds else min(gap, row["demand"], row["supply"])
        price = row["unit_price_cents"]
        status = "hold" if holds else ("candidate" if quantity else "no_volume")
        proposals.append(dict(id=row["id"], supplier=supplier, buyer=buyer, item=item,
                              sector=row["sector"], unit=row["unit"], status=status,
                              unit_price_cents=price, demand=row["demand"], supply=row["supply"],
                              evidence=row["evidence"], reasons=holds, gap=gap,
                              restored_units=quantity, restored_cents=quantity * price,
                              gap_cents=gap * price))
        current, projected = groups.setdefault((buyer, item), (Counter(), Counter()))
        current[supplier] += row["current"]
        projected[supplier] += row["current"] + quantity

    exposure = []
    for (buyer, item), (before, after) in sorted(groups.items()):
        def share(volumes):
            return max(volumes.values()) / volumes.total() if volumes.total() else None
        old, new = share(before), share(after)
        exposure.append(dict(buyer=buyer, item=item, current_top_share=old,
                             projected_top_share=new, supplier_count=sum(v > 0 for v in after.values()),
                             majority_source=new is not None and new > 0.5,
                             concentration_rising=old is not None and new > old))
    return dict(as_of=as_of.isoformat(), currency=plan["currency"], period="annual",
                action="review_only", gap_cents=sum(r["gap_cents"] for r in proposals),
                restored_cents=sum(r["restored_cents"] for r in proposals),
                held=sum(r["status"] == "hold" for r in proposals),
                proposals=proposals, exposure=exposure,
                review_questions=[
                    "What evidence confirms both parties still want this transaction?",
                    "Which barriers caused the gap and which remain unresolved?",
                    "Would this displace local suppliers or create dependence on one source?",
                    "Who can verify delivery, payment and community benefit independently?"
                ])


def render(report):
    def money(cents):
        return f"{report['currency']} {cents // 100:,}.{cents % 100:02d}"

    def percent(share):
        return "unknown" if share is None else f"{share:.1%}"

    print("CIVILIAN TRADE REVIEW  / ", report["as_of"], " / ",
          "synthetic example" if report["demo"] else "operator inputs")
    print("Annual gap at scenario prices   ", money(report["gap_cents"]))
    print("Potential annual restoration    ", money(report["restored_cents"]))
    print("Held proposals                 ", report["held"])
    for row in report["proposals"]:
        print(f"\n{row['id']}  {row['supplier']} -> {row['buyer']}  {row['item']}  {row['status']}")
        print(f"  {row['restored_units']:,} of {row['gap']:,} missing {row['unit']}  "
              f"{money(row['restored_cents'])}  Evidence {row['evidence'] or 'missing'}")
        if row["reasons"]:
            print("  Review required for " + ", ".join(row["reasons"]))
    print("\nLargest supplier by units within the supplied routes")
    for group in report["exposure"]:
        flags = [name for name in ("majority_source", "concentration_rising") if group[name]]
        print(f"  {group['buyer']}  {group['item']}  {percent(group['current_top_share'])} -> "
              f"{percent(group['projected_top_share'])}  {' '.join(flags)}")
    print("\nReview only. No legal clearance, GDP estimate or conflict prediction.")
    for question in report["review_questions"]:
        print(" •", question)


DEFAULT_TOPIC = ("Which civilian trade barriers could willing partners address together, "
                 "and how would we measure delivery, local benefit and dependence?")
QUESTIONS = (
    "What evidence documents the disruption and its causes?",
    "What lawful, voluntary alternatives could restore access without displacing local producers?",
    "How could both sides verify delivery, payment and who benefits?",
    "Which supplier dependencies or distributional harms warrant stopping or revising the proposal?",
)


class Review:
    """One bounded case per assignment. Never attach the original plan to the feed."""

    questions = QUESTIONS

    def __init__(self, report, topic=None):
        self.steer(DEFAULT_TOPIC if topic is None else topic)
        self.brief = dict(mode="public_research", topic=self.topic, cases=[], action="review_only")
        if report is None:
            return
        self.brief.update(mode="fictional_demo" if report["demo"] else "operator_scenario",
                          as_of=report["as_of"], currency=report["currency"], period="annual")
        for row in report["proposals"]:
            if row["status"] == "candidate":
                # Deliberate allowlist. Do not include free-form identifiers or evidence paths.
                case = {key: row[key] for key in
                        ("supplier", "buyer", "sector", "gap", "restored_units", "restored_cents")}
                if report["demo"]:
                    case.update(item=row["item"], unit=row["unit"])
                self.brief["cases"].append(case)
        check(self.brief["cases"], "No eligible restoration proposals. Review the offline report first.")

    def steer(self, topic):
        check(topic.strip() and len(topic) <= 4096, "Provide a topic of 1–4096 characters")
        self.topic = topic.strip()

    def context(self, turn, role, reviewing, synthesis):
        cases = self.brief["cases"]
        cycle, index = divmod(turn, len(cases) or 1)
        if synthesis:
            work = "Summarize dated evidence, disagreements, missing checks and a measurable next step."
        elif role.startswith("peer"):
            work = ("Challenge the preceding assessment and check arithmetic and local alternatives."
                    if reviewing else
                    "Find dated primary sources with links, distinguish gross trade from new value added.")
        else:
            work = "Ask about the current case, identify the parties affected and invite evidence."
        result = dict(mode=self.brief["mode"], topic=self.topic, question=self.questions[cycle % len(self.questions)],
                      work=work, limits="Discussion only. No outreach, commitments or claims of legal clearance or conflict prevention.")
        if cases:
            result.update(case_number=index+1, case_count=len(cases), case=cases[index],
                          as_of=self.brief["as_of"])
        if "currency" in self.brief:
            result.update(currency=self.brief["currency"],
                          interpretation="Annual scenario in cents and units. Treat figures as unverified assumptions.")
        return result


def run(args):
    report = None
    if args.screening:
        import tenders
        report = tenders.discover(args)
    elif args.demo or args.plan:
        plan = read_plan(DEMO if args.demo else args.plan)
        day = valid_day("2026-12-20") if args.demo else date.today()
        report = analyse(plan, day)
        report["demo"] = args.demo
    if args.profile is not None or args.brief:
        review = (tenders.TenderReview if args.screening else Review)(report, args.topic)
        if args.brief:
            print(json.dumps(review.brief, allow_nan=False))
            return
        from discuss import launch
        signal.signal(signal.SIGTERM, signal.default_int_handler)
        launch(args, review)
    elif args.html:
        from market_report import render_html
        print(render_html(report))
    elif args.json:
        print(json.dumps(report, allow_nan=False))
    else:
        (tenders.render if args.screening else render)(report)
