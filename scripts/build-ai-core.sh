#!/usr/bin/env bash
set -euo pipefail
cd "$(dirname "$0")/.."
case "${1:-build}" in
  build) exec cargo build --locked --release -p ai-core --bin AI-CORE ;;
  run)   exec cargo run --locked --release -p ai-core --bin AI-CORE ;;
  test)  exec cargo test --locked -p ai-core ;;
  *) echo "Usage: $0 [build|run|test]" >&2; exit 2 ;;
esac
