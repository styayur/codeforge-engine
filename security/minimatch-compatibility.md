# Development glob dependency remediation

GHSA-g3hv-75wg-m249 affects minimatch >=7 and <11.0.1. GHSA-cf2h-pxjq-68xw
affects 11.0.0 through 11.0.6, and GHSA-c859-jr93-m5j4 affects 7.4.0 through
11.0.7. Pin the affected TypeScript-ESLint/ESLint consumers to 11.0.12, whose
Node engine remains `20 || >=22`; the repository's Node 22/24 runners satisfy
it. Existing minimatch 3.x CommonJS-function consumers are deliberately unchanged.

These dependencies classify checked-in source/config paths during linting and
TypeScript project discovery; they are not imported by product runtime source.
The security concern is malicious glob preprocessing with optimizationLevel 2.
The targeted consumers use the modern named `Minimatch`/`minimatch` APIs, which
remain available in v11. CI runs the actual lint, compiler and build/browser
suite, plus the bounded compatibility fixture below. No forced peer resolution,
blanket audit ignore, or vulnerable version downgrade is used.

`verify-minimatch.mjs` locates the patched matcher through each installed consumer.
The fixture checks wildcard matching and optimization-level-2 preprocessing.
Each child process has a strict time limit. Run the fixture from the package
directory after a frozen-lockfile install; the lockfile pins resolved versions.

References:
- https://github.com/advisories/GHSA-g3hv-75wg-m249
- https://github.com/advisories/GHSA-cf2h-pxjq-68xw
- https://github.com/advisories/GHSA-c859-jr93-m5j4

The maintainer fixed the subsequent shared matcher cache advisories [GHSA-3924-r96c-gp9w](https://github.com/advisories/GHSA-3924-r96c-gp9w),
[GHSA-2mvf-44v5-7m6v](https://github.com/isaacs/minimatch/security/advisories/GHSA-2mvf-44v5-7m6v) and
[GHSA-49wm-jrhm-7jr8](https://github.com/isaacs/minimatch/security/advisories/GHSA-49wm-jrhm-7jr8) through 11.0.12.
