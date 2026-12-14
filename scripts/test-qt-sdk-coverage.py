"""Fail when a production SDK hook is not referenced by the Qt client."""
import re
from pathlib import Path

root = Path(__file__).resolve().parents[1]
header = (root / "sdk/c/include/thematrix.hpp").read_text()
c_header = (root / "sdk/c/include/thematrix.h").read_text()
client = (root / "apps/desktop-qt/main.cpp").read_text()
qml = (root / "apps/desktop-qt/Main.qml").read_text()

methods = set(re.findall(r"std::string (\w+)\(", header)) - {"check"}
missing = [m for m in methods if f"->{m}(" not in client]
assert not missing, f"SDK methods missing: {missing}"
actions = set(re.findall(r"\bTM_MATRIX_\w+\b", c_header))
assert all(a in client for a in actions), "Matrix action coverage gap"
for version in ("tm_c_sdk_version", "tm_engine_api_version", "tm_network_api_version"):
    assert version + "(" in client
ops = set(re.findall(r'command\("(\w+)"', qml)) | set(re.findall(r'confirm\("(\w+)"', qml))
assert all(f'"{op}"' in client for op in ops), f"Unknown QML operations: {ops}"
print(f"PASS source coverage: {len(methods)} methods, {len(actions)} Matrix variants, {len(ops)} QML operations")
