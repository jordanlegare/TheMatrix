"""Read a private Matrix roster and pipe selected credentials to AI-CORE."""
import csv
import re
import subprocess
import sys


def is_header(row):
    labels = [re.sub(r"[ _-]", "", field.strip().lower()) for field in row]
    return (labels[0] in {"username", "user", "login", "localpart"}
            and labels[1] in {"matrixid", "matrixuserid", "mxid", "userid"}
            and labels[2] == "password")


def read_users(path):
    accounts = []
    seen = {}
    first = True
    with open(path, encoding="utf-8-sig", newline="") as source:
        for number, row in enumerate(csv.reader(source, strict=True), 1):
            if not row or (len(row) == 1 and not row[0].strip()):
                continue
            if len(row) != 3:
                sys.exit(f"Expected username,Matrix ID,password at record {number}.")
            if first and is_header(row):
                first = False
                continue
            first = False
            name, user, password = row
            name, user = name.strip(), user.strip()
            if len(user) > 512 or not re.fullmatch(
                    r"@[a-zA-Z0-9._=+/-]+:[a-zA-Z0-9.-]+(?::[0-9]+)?", user):
                sys.exit(f"Record {number}: expected @name:server in column 2.")
            if user.split(":", 1)[0] != "@" + name:
                sys.exit(f"Record {number}: username must match the Matrix ID local part.")
            if not 1 <= len(password.encode()) <= 4096 or "\0" in password:
                sys.exit(f"Record {number}: expected a 1-4096 byte password without NUL.")
            key = user.lower()
            if key in seen:
                sys.exit(f"Record {number}: duplicate Matrix ID from record {seen[key]}.")
            seen[key] = number
            accounts.append((user, password))
            if len(accounts) == 256:
                break
    available = len(accounts) - 2
    if available < 1:
        sys.exit("Provide a supervisor, an admin and at least one peer.")
    return accounts


def select_users(accounts):
    available = len(accounts) - 2
    default = min(2, available)
    print(f"How many peers should join (1-{available}, default {default})? ",
          end="", file=sys.stderr, flush=True)
    answer = input().strip() or str(default)
    if not re.fullmatch("[0-9]{1,3}", answer) or not 1 <= int(answer) <= available:
        sys.exit(f"Choose between 1 and {available} peers.")
    return accounts[:2 + int(answer)]


if __name__ == "__main__":
    check = len(sys.argv) == 3 and sys.argv[1] == "--check"
    if not check and len(sys.argv) != 5:
        sys.exit("For offline validation, use ai-core-users.py --check FILE.")
    try:
        accounts = read_users(sys.argv[2])
        if check:
            print(f"Valid roster: 1 supervisor, 1 admin, {len(accounts) - 2} available peers.")
            sys.exit(0)
        selected = select_users(accounts)
    except (OSError, UnicodeError, csv.Error):
        sys.exit("Cannot read the CSV. Check file access, UTF-8 encoding and quoting.")
    except EOFError:
        sys.exit("Missing peer count. Run in a private terminal.")
    fields = [sys.argv[1], str(len(selected))]
    for account in selected:
        fields.extend(account)
    # Start AI-CORE only after validation. Credentials travel through stdin.
    result = subprocess.run(
        [sys.argv[3], "connector", "supervise-csv", sys.argv[4]],
        input=("\0".join(fields) + "\0").encode())
    sys.exit(result.returncode)
