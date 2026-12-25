# Security

Please report suspected vulnerabilities privately via [GitHub Security Advisories](https://github.com/indexable-inc/blaze/security/advisories/new), not public issues. Include the affected commit, target, reproducer and expected impact if possible. There is no bounty or guaranteed response time.

Blaze is experimental and has not had an independent security audit. Build scripts, procedural macros, tests and programs may execute code from the workspace; do not treat an untrusted project as safe to run merely because Blaze compiles it. The local build store is not a trust boundary: restrict write access to your user. Check the implementation before relying on any particular sandbox or artifact-provenance guarantee. Git dependencies are fetched using `git`, and HTTP uses `ureq`; inspect sources and lockfile checksums when consuming third-party code.
