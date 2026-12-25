---
name: debugging
description: "Diagnosing a reproducible compiler or build-tool failure."
---

# Debugging

Reproduce the exact failure and record command, nightly, OS, input and exit status. Follow the live call path from the CLI, not historical plans. Minimize failing input; separate parser/type/checker/backend/runtime and infrastructure failures. Test the hypothesis with the smallest targeted Cargo command; then run the user-facing command when the issue spans layers. Preserve the original error rather than silently retrying or falling back. If a long command stops progressing, inspect process state before killing it. Report what remains unverified.
