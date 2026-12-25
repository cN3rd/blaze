---
name: runtime-code
description: "Changing Blaze runner, launcher, user-code execution or operating-system boundaries."
---

# Runtime code

Treat launched programs, build scripts and procedural macros as potentially untrusted. Keep execution policy at an explicit boundary and never assert sandbox coverage without verifying the concrete platform path. Make file and process ownership explicit; close and clean up resources on all error paths. Separate pure planning from OS actions so failure and recovery can be tested. For durable or concurrent operations add targeted crash/interleaving regression cases and run a real end-to-end smoke. Use std or maintained crates rather than duplicating OS or network stacks.
