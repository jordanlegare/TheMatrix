"""Public procurement sources, private invitations and Canadian award history."""
from collections import Counter
from concurrent.futures import ThreadPoolExecutor
from http.client import HTTPException
import csv
from datetime import date, datetime, timedelta, timezone
import io
import json
import re
from urllib.parse import parse_qs, urlencode, urlsplit
from urllib.request import build_opener

from cooperation import read_plan
from ledger import check
from tenders import DirectOnly, FEED, FIELDS, MAX_BYTES, normalize, phrases

UK = {
    "find-tender": "https://www.find-tender.service.gov.uk/api/1.0/ocdsReleasePackages",
    "contracts-finder": "https://www.contractsfinder.service.gov.uk/Published/Notices/OCDS/Search",
}
BANK = "https://search.worldbank.org/api/v2/procnotices"
AWARDS = "https://canadabuys.canada.ca/opendata/pub/{}-{}-awardNotice-avisAttribution.csv"


def download(url, limit=MAX_BYTES):
    with build_opener(DirectOnly()).open(url, timeout=25) as stream:
        raw = stream.read(limit + 1)
    check(len(raw) <= limit, "Procurement feed exceeds download limit")
    return raw


def timestamp(value):
    parsed = datetime.fromisoformat(value.removesuffix("Z") + ("+00:00" if value.endswith("Z") else ""))
    check(parsed.tzinfo is not None, "Deadline requires a UTC offset")
    return parsed.astimezone(timezone.utc)


def record(source, ref, **values):
    check(re.fullmatch(r"[A-Za-z0-9._:/-]{1,120}", ref), "Invalid market reference")
    row = dict.fromkeys(FIELDS, "")
    row.update(source=source, reference=ref, revision=0, status="Open")
    row.update(values)
    return row


def uk_notices(source, pages):
    base = UK[source]
    url = base + "?limit=100&stages=tender"
    latest = {}
    for _ in range(pages):
        data = json.loads(download(url, 10 * 1024 * 1024))
        check(len(data["releases"]) <= 100, "Unexpected UK page size")
        for release in data["releases"]:
            key = release["ocid"]
            stamp = timestamp(release["date"])
            if key not in latest or stamp > latest[key][0]:
                latest[key] = stamp, release
        link = data.get("links", {}).get("next")
        if not link:
            break
        # Never follow a server-provided destination or change feed filters.
        params = parse_qs(urlsplit(link).query)
        cursor = params["cursor"][0]
        check(len(cursor) <= 2048, "Unexpected UK cursor")
        until = "updatedTo" if source == "find-tender" else "publishedTo"
        url = base + "?limit=100&stages=tender&" + urlencode({until: params[until][0], "cursor": cursor})
    for stamp, release in latest.values():
        t = release.get("tender", {})
        end = t.get("tenderPeriod", {}).get("endDate")
        if t.get("status") != "active" or not end or "tenderCancellation" in release.get("tag", []):
            continue
        ref = release["id"]
        check(re.fullmatch(r"[A-Za-z0-9-]+", ref), "Unexpected UK release ID")
        document = ("https://www.find-tender.service.gov.uk/Notice/" + ref if source == "find-tender"
                    else "https://www.contractsfinder.service.gov.uk/Notice/" + ref.rsplit("-", 1)[0])
        locations = {address.get(key, "") for item in t.get("items", [])
                     for address in item.get("deliveryAddresses", [])
                     for key in ("countryName", "region", "locality")}
        period = t.get("contractPeriod", {})
        try:
            deadline = {"close": timestamp(end)}
        except ValueError:
            day = date.fromisoformat(end[:10])
            deadline = dict(close=datetime.combine(day, datetime.min.time(), timezone.utc) - timedelta(hours=14),
                            local_time=day.isoformat() + " (verify closing time and zone)")
        yield record(source, ref, **deadline, revision=int(stamp.timestamp()),
                     titleeng=t.get("title", ""), descriptioneng=t.get("description", ""),
                     solicitation=release["ocid"], buyer=release.get("buyer", {}).get("name", ""),
                     regioneng=", ".join(sorted(locations - {""})), document=document,
                     type="OCDS tender", stage="bid", method=t.get("procurementMethod", ""),
                     access=t.get("procurementMethod") == "open",
                     start=period.get("startDate", ""), end=period.get("endDate", ""),
                     classification=t.get("classification", {}).get("id", ""))


def bank_notices(pages):
    seen = set()
    for page in range(pages):
        url = BANK + "?format=json&rows=100&os=" + str(100 * page)
        data = json.loads(download(url, 10 * 1024 * 1024))
        rows = data["procnotices"]
        check(len(rows) <= 100, "Unexpected World Bank page size")
        for row in rows:
            ref, kind = row["id"], row["notice_type"]
            if ref in seen or row.get("notice_status") != "Published":
                continue
            seen.add(ref)
            if kind not in {"Invitation for Bids", "Request for Expression of Interest",
                            "Invitation for Prequalification", "Request for Proposals"}:
                continue
            check(re.fullmatch(r"OP[0-9]+", ref), "Unexpected World Bank identifier")
            if not row.get("submission_deadline_date"):
                continue
            day = date.fromisoformat(row["submission_deadline_date"][:10])
            # Earliest possible start of the deadline day. No timezone inference.
            cutoff = datetime.combine(day, datetime.min.time(), timezone.utc) - timedelta(hours=14)
            clock = row.get("submission_deadline_time") or ""
            if not re.fullmatch(r"(?:[01][0-9]|2[0-3]):[0-5][0-9]", clock):
                clock = "unknown"
            yield record("world-bank", ref, close=cutoff,
                         local_time=f"{day} {clock} local (verify zone)",
                         type=kind, stage="pipeline" if "Expression" in kind or "Prequalification" in kind else "bid",
                         access=False, method=row.get("procurement_method_name", ""),
                         titleeng=row.get("bid_description", ""), descriptioneng=row.get("project_name", ""),
                         solicitation=row.get("bid_reference_no", ""), buyer=row.get("contact_organization", ""),
                         country=row.get("contact_ctry_name", ""),
                         document="https://projects.worldbank.org/en/projects-operations/procurement-detail/" + ref)
        if len(rows) < 100:
            break


def invitations(path):
    rows = read_plan(path)
    check(isinstance(rows, list) and len(rows) <= 1000, "Expected up to 1,000 private invitations")
    fields = {"reference", "title", "description", "buyer", "region", "deadline", "stage"}
    seen = set()
    for row in rows:
        check(isinstance(row, dict) and set(row) == fields and
              all(isinstance(x, str) and x.strip() for x in row.values()) and
              row["stage"] in ("bid", "pipeline") and row["reference"] not in seen,
              "Invalid or duplicate private invitation")
        seen.add(row["reference"])
        yield record("private", row["reference"], close=timestamp(row["deadline"]),
                     stage=row["stage"], access=True, method="invitation", type="private",
                     titleeng=row["title"], descriptioneng=row["description"],
                     buyer=row["buyer"], regioneng=row["region"])


def public_sources(market, pages):
    names = list(UK) if market in ("global", "uk") else []
    if market in ("global", "world-bank"):
        names.append("world-bank")
    if market == "global":
        names.append("canadabuys")

    def fetch(name):
        if name == "canadabuys":
            return download(FEED)
        return list(bank_notices(pages) if name == "world-bank" else uk_notices(name, pages))

    raw, records, errors = None, [], []
    with ThreadPoolExecutor(max_workers=4) as pool:
        tasks = {name: pool.submit(fetch, name) for name in names}
        for name, task in tasks.items():
            try:
                data = task.result()
            except (OSError, HTTPException, KeyError, TypeError, ValueError, AttributeError) as exc:
                errors.append(name + " (" + type(exc).__name__ + ")")
                continue
            if name == "canadabuys":
                raw = data
            else:
                records.extend(data)
    check(len(errors) < len(names), "No procurement source available. Check feed access and format.")
    return raw, records, errors


def changes(report, path):
    check(path.is_file(), "Expected a previous report JSON file")
    with path.open("rb") as stream:
        raw = stream.read(8 * 1024 * 1024 + 1)
    check(len(raw) <= 8 * 1024 * 1024, "Previous report exceeds 8 MiB")
    old = json.loads(raw.decode("utf-8"))
    check(isinstance(old, dict) and old.get("source") == report["source"] and
          isinstance(old.get("results"), list) and len(old["results"]) <= 250,
          "Expected a previous report from the same market")

    def key(row):
        check(isinstance(row, dict) and isinstance(row.get("source"), str) and
              isinstance(row.get("reference"), str), "Invalid previous result")
        identity = row.get("solicitation") if row["source"] in UK else row["reference"]
        check(isinstance(identity, str) and identity, "Invalid previous opportunity ID")
        return row["source"], identity

    previous = {key(row): row for row in old["results"]}
    for row in report["results"]:
        before = previous.pop(key(row), None)
        if before is None:
            row["change"] = "new_to_shortlist"
        else:
            fields = ("revision", "reference", "closes", "stage", "status", "reasons", "title", "buyer", "region")
            row["change"] = "changed" if any(row.get(k) != before.get(k) for k in fields) else "unchanged"
    report["absent_from_shortlist"] = len(previous)


def history(args, terms, today):
    """Count distinct awards. Keep amounts and currencies as reported, never sum amendments."""
    if args.award_file:
        check(args.award_file.is_file(), "Expected a regular award CSV")
        with args.award_file.open("rb") as stream:
            raw = stream.read(2 * MAX_BYTES + 1)
        check(len(raw) <= 2 * MAX_BYTES, "Award file exceeds 64 MiB")
        source = "local_awards"
    else:
        year = args.awards
        check(2022 <= year <= today.year, "Use the fiscal start year, 2022 or later")
        source = AWARDS.format(year, year + 1)
        raw = download(source, 2 * MAX_BYTES)
    rows = csv.DictReader(io.StringIO(raw.decode("utf-8-sig"), newline=""), strict=True)
    fields = {"ref": FIELDS["reference"], "revision": FIELDS["revision"], "buyer": FIELDS["buyer"],
              "title": FIELDS["titleeng"], "fr": FIELDS["titlefra"], "date": "contractAwardDate-dateAttributionContrat",
              "end": "contractEndDate-dateFinContrat", "status": "awardStatus-attributionStatut-eng",
              "supplier": "supplierLegalName-nomLegalFournisseur-eng", "currency": "contractCurrency-contratMonnaie",
              "amount": "contractAmount-montantContrat", "total": "totalContractValue-valeurTotaleContrat"}
    check(set(fields.values()) <= set(rows.fieldnames or []), "Expected CanadaBuys award CSV")
    items = {}
    for number, row in enumerate(rows, 1):
        check(number <= 30000 and None not in row and None not in row.values(), "Invalid or oversized award file")
        entry = {k: row[v].strip() for k, v in fields.items()}
        ref = entry["ref"]
        check(ref and re.fullmatch("[0-9]{1,8}", entry["revision"]), "Invalid award reference or amendment")
        rev = int(entry["revision"])
        if ref not in items or rev > int(items[ref]["revision"]):
            items[ref] = entry
        elif rev == int(items[ref]["revision"]):
            check(items[ref] == entry, "Conflicting award amendment")
    pattern = phrases(terms)
    matches = [x for x in items.values() if x["status"] in ("Active", "Expired") and
               any(pattern.search(normalize(x[k])) for k in ("title", "fr"))]
    buyers = Counter(x["buyer"] for x in matches if x["buyer"])
    watch = [x for x in matches if x["status"] == "Active" and
             today.isoformat() <= x["end"] <= (today+timedelta(days=365)).isoformat()]
    return dict(source=source, scanned=len(items), matches=len(matches),
                repeat_buyers=[(k, n) for k, n in buyers.most_common(20) if n > 1],
                upcoming_ends=sorted(watch, key=lambda x: x["end"])[:25],
                awards=sorted(matches, key=lambda x: x["date"], reverse=True)[:50])
