# Contributing to NewModem V5

Thanks for your interest. A few things to know before you send a patch.

## Licence and the DCO

NewModem V5 is **GPL-3.0-or-later** (the `crates/collector` crate is
**AGPL-3.0-or-later**). By contributing, you agree to license your contribution
under the same terms. See [NOTICE](NOTICE).

This project uses a **Developer Certificate of Origin (DCO)**, not a Contributor
License Agreement. You keep the copyright on your contribution; you are not
assigning anything to anyone. That is the point: because the copyright stays
distributed among contributors, **nobody — not even the lead author — can
relicense the project into a closed one later**. A CLA with copyright
assignment is exactly how open projects get closed down, so we do not use one.

Certify your contribution by signing off each commit:

```bash
git commit -s -m "fix(gui): …"
```

which appends:

```
Signed-off-by: Your Name <your.email@example.com>
```

By signing off you certify the [DCO 1.1](https://developercertificate.org/):
that you wrote the patch, or have the right to submit it under the project's
licence.

## Rules of the code base

[`CLAUDE.md`](CLAUDE.md) holds the hard rules (layering, no feature switches,
stateless RX windows, relative thresholds, tests). In short:

- **Code, comments, identifiers, log messages, commit messages and PR
  descriptions: English.**
- **User-facing GUI strings: French** (and English). They live in
  `apps/gui/src/i18n/{fr,en}.json` — add every key to **both**.
- Every DSP module ships unit tests; every PHY feature ships a TX -> channel
  simulator -> RX test.

## Commits

Small commits, one concern each, with the prefixes of the existing history:

```
phy: …    dsp: …    worker: …    gui: …    cli: …    fix(scope): …    docs: …
```

Add an entry to `docs/CHANGELOG-dev.md` for each step.

## Building and checking

See the build sections of the [README](README.md). Before sending a patch:

```bash
scripts/check.sh      # rustfmt, clippy -D warnings, tests, forbidden-terms grep
```

## Scope of a patch

The modem is a protocol implementation with peers in the field. The frame
format is specified in [`docs/V5_FRAME_SPEC.md`](docs/V5_FRAME_SPEC.md), the
single source of truth: a change to the frame, the superframe layout, the CTRL
block, the profile table or the pilots breaks interoperability with every
station running a released version. If your patch touches any of those, say so
explicitly in the PR description and expect a discussion about versioning
before it is merged.

## Third-party native libraries

Any new native dependency must be GPL-compatible. `NOTICE` lists the current
set and the one exception (the proprietary SDRplay API, covered by an
additional permission under GPLv3 section 7, and loaded at run time so it is
never bundled). Do not add a dependency that would require relicensing the
project.
