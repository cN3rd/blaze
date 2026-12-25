---
name: perf-and-tracing
description: "Measuring or diagnosing Blaze compiler and build performance."
---

# Performance and tracing

Measure an exact source tree and state whether the cache was cold or warm. Reproduce a representative workload before optimization; collect timing and a profile or stack sample and fix the measured bottleneck. Compare baseline and candidate on the same host with equivalent inputs and caches. For incremental paths, measure scaling with changed items, not just total elapsed time. Do not report speedups from an incomplete check, unchecked outputs, or unrelated builds. Keep long healthy builds running; investigate lack of progress before termination.
