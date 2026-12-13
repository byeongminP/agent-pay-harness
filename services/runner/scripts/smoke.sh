#!/bin/sh
# Smoke the runner against in-process stand-ins. When the C0 stubs and
# Postgres are already listening, the same command also calls them.
set -eu
cd "$(dirname "$0")/../../.."
exec cargo run -p runner --bin harness-runner -- --smoke
