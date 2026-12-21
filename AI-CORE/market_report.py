"""Offline HTML report. Never interpret notice content as markup."""
from html import escape
from urllib.parse import urlsplit


def text(value):
    return escape(str(value or "—"))


def link(url):
    hosts = {"www.contractsfinder.service.gov.uk", "www.find-tender.service.gov.uk",
             "canadabuys.canada.ca", "projects.worldbank.org"}
    if not url or urlsplit(url).netloc not in hosts or not url.startswith("https://"):
        return ""
    return f'<a rel="noreferrer" href="{text(url)}">Source or attachment ↗</a>'


def render_html(report):
    out = ["""<!doctype html><html lang="en"><meta charset="utf-8">
<meta name="viewport" content="width=device-width, initial-scale=1">
<meta http-equiv="Content-Security-Policy" content="default-src 'none'; style-src 'unsafe-inline'; script-src 'nonce-filter'; base-uri 'none'; form-action 'none'">
<title>AI-CORE | Procurement review</title>
<style>
body{font:16px/1.55 system-ui;color:#163334;background:#f3f6f5;max-width:1050px;margin:auto;padding:2vw}
header{background:#093637;color:white;padding:1.5rem;border-radius:12px}h1,h2,h3{line-height:1.2}
article,aside,details{background:white;padding:1rem 1.4rem;margin:.9rem 0;border-radius:10px;overflow-wrap:anywhere}
article{border-left:6px solid #14775d}article.hold{border-color:#ac5624}article.verify_only{border-color:#886900}
input,select{font:inherit;border:1px solid #789;margin:4px 0;padding:.45rem;max-width:100%}
summary{cursor:pointer;font-weight:bold}a{color:#006459}small{font-size:.88rem}strong{color:#87430e}
@media print{form{display:none}article{break-inside:avoid}}
</style><body><header>AI-CORE &nbsp; / &nbsp; COOPERATE<h1>Procurement review</h1>""",
           f'{report["scanned"]} screened · {report["matches"]} matches · {report["review_count"]} for review'
           f' · {report["verify_only"]} verification only<br><small>{text(report["as_of"])}</small></header>']
    if report["unavailable"]:
        out.append("<aside><strong>Partial coverage</strong> " + text(", ".join(report["unavailable"])) + "</aside>")
    out.append("<aside>" + " · ".join(f"{text(k)} {v}" for k, v in report["sources"].items())
               + "<p>Counts are records, not unique purchases. Confirm current terms and all amendments. "
                 "Contract dates may differ from delivery dates. Keep this report private.</p></aside>")
    if "absent_from_shortlist" in report:
        out.append(f'<p>{report["absent_from_shortlist"]} previous entries absent. Current status unknown.</p>')
    out.append("""<h2>Shortlist</h2><form><label>Filter <input type="search" id="query"></label>
<label>Status <select id="status"><option value="">All</option><option value="review">Review</option>
<option value="verify_only">Verify only</option><option value="hold">Hold</option></select></label>
<output id="count"></output></form>""")
    for r in report["results"]:
        out.append(f'<article class="{text(r["status"])}"><b>{text(r["status"])} · {text(r["stage"])} · '
                   f'{text(r["source"])}</b> {text(r.get("change")) if r.get("change") else ""}'
                   f'<h3>{text(r["title"])}</h3>{text(r["buyer"])} · {text(r["region"])}'
                   f'<p><b>Closing</b> {text(r["closes"])}<br><b>Reference</b> {text(r["reference"])} · '
                   f'{text(r["solicitation"])} · revision {r["revision"]}<br>'
                   f'<b>Expected contract</b> {text(r["contract_start"])} to {text(r["contract_end"])}</p>'
                   f'<p>{text(r["evidence"])}</p><p>{text(r["timing_excerpt"]) if r["timing_excerpt"] else ""}</p>'
                   f'<strong>{escape(" / ".join(r["reasons"]))}</strong> '
                   f'<small>Supplier checks • {text(r["comparison"])}</small> {link(r["document"])}</article>')
    if "history" in report:
        h = report["history"]
        out.append(f'<h2>Canadian award history</h2>{h["matches"]} matching award titles. '
                   'Reported end dates do not confirm another competition.')
        for title, rows in (("Reported ends within one year", h["upcoming_ends"]), ("Recent awards", h["awards"])):
            out.append("<details><summary>" + title + "</summary>")
            for row in rows:
                out.append(f'<p><b>{text(row["title"])}</b> · {text(row["ref"])}<br>'
                           f'{text(row["buyer"])} → {text(row["supplier"])}<br>'
                           f'Award {text(row["date"])} · End {text(row["end"])}</p>')
            out.append("</details>")
    out.append("""<script nonce="filter">
const q=document.querySelector('#query'), s=document.querySelector('#status');
const rows=[...document.querySelectorAll('article')];
function refresh(){
 let n=0;
 for(const r of rows){
  r.hidden=(s.value && r.className!==s.value)||!r.textContent.toLowerCase().includes(q.value.toLowerCase());
  if(!r.hidden)n++;
 }
 document.querySelector('#count').textContent=n+' of '+rows.length+' displayed';
}
q.oninput=s.onchange=refresh;
document.querySelector('form').onsubmit=e=>e.preventDefault();
refresh();
</script></body></html>""")
    return "\n".join(out)
