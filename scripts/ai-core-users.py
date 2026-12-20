"""Read a private Matrix roster and pipe selected credentials to AI-CORE."""
import csv
import re
import sys


def select_users(path):
    accounts = []
    seen = set()
    with open(path, encoding="utf-8-sig", newline="") as source:
        for number, row in enumerate(csv.reader(source, strict=True), 1):
            if not row:
                continue
            if len(row) != 3:
                sys.exit(f"Expected username,Matrix ID,password at record {number}.")
            name, user, password = row
            if (not re.fullmatch(r"@[a-zA-Z0-9._=+/-]+:[a-zA-Z0-9.-]+(?::[0-9]+)?", user)
                    or user.split(":", 1)[0] != "@" + name
                    or len(user) > 512 or not 1 <= len(password.encode()) <= 4096
                    or "\0" in password or user.lower() in seen):
                sys.exit(f"Invalid or duplicate Matrix account at record {number}.")
            seen.add(user.lower())
            accounts.append((user, password))
            if len(accounts) == 256:
                break
    available = len(accounts) - 2
    if available < 1:
        sys.exit("Provide a supervisor, an admin and at least one peer.")
    default = min(6, available)
    print(f"How many peers should join (1-{available}, default {default})? ",
          end="", file=sys.stderr, flush=True)
    answer = input().strip() or str(default)
    if not re.fullmatch("[0-9]{1,3}", answer) or not 1 <= int(answer) <= available:
        sys.exit(f"Choose between 1 and {available} peers.")
    return accounts[:2 + int(answer)]


if __name__ == "__main__":
    try:
        selected = select_users(sys.argv[2])
    except (OSError, UnicodeError, csv.Error, EOFError):
        sys.exit("Could not read the UTF-8 account CSV or peer count.")
    fields = [sys.argv[1], str(len(selected))]
    for account in selected:
        fields.extend(account)
    sys.stdout.buffer.write(("\0".join(fields) + "\0").encode())
