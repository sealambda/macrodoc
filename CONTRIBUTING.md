# Contributing to Macrodoc

Thank you for helping. This guide covers how a change gets from your machine to `main`. It applies to people and to AI agents.

Macrodoc follows the [Sealambda contributing guide](https://github.com/sealambda/.github/blob/main/CONTRIBUTING.md) with two differences, both explained below: every commit carries a DCO sign-off, and pull requests land by squash.

## Before you start

- **A bug or a question:** open an issue with the form that fits. For a vulnerability, follow [`SECURITY.md`](SECURITY.md) and never open a public issue.
- **A change to an invariant, a file format, or a dependency:** open an issue first and agree on the approach. The 12 invariants live in [`AGENTS.md`](AGENTS.md); changing one needs a decision record ([`docs/decisions/`](docs/decisions/README.md)).
- **Anything smaller:** send the pull request.

Everyone who takes part follows the [Code of Conduct](CODE_OF_CONDUCT.md).

## Setup

You need [Nix](https://nixos.org/) with flakes. The flake pins every compiler, SDK, and linter.

```bash
git clone https://github.com/sealambda/macrodoc.git
cd macrodoc
nix develop
env CARGO_NET_OFFLINE=false cargo fetch --locked
m-env-doctor
```

`nix develop` installs the Git hooks and keeps every cache inside `.direnv/`. Never configure a tool to write outside `.direnv/`. After the first `cargo fetch`, and one `m-android --online` if you build Android, everything runs offline.

[First Local Build and Synthetic Scan](docs/tutorials/first-local-build-and-scan.md) walks through the first build. The [CLI reference](docs/reference/cli-and-commands.md) lists every `m-*` command.

## Commits

```text
type(scope): summary in the imperative

Why the change exists: the problem, and why this is the fix.

Assisted-by: <tool> (<model>)
Signed-off-by: Your Name <you@example.com>
```

- **Conventional Commits.** Follow [Conventional Commits 1.0.0](https://www.conventionalcommits.org/en/v1.0.0/). The body says why; the diff shows what.

- **Sign off every commit** with `git commit -s`. The `Signed-off-by` trailer certifies the [Developer Certificate of Origin 1.1](https://developercertificate.org/). Macrodoc asks for no contributor license agreement, and you keep your copyright. Only a person signs off.

- **Sign every commit.** `main` accepts only verified signatures, and GitHub checks the commits of your branch too. SSH signing takes three settings, plus adding the key to GitHub as a signing key:

  ```bash
  git config --global gpg.format ssh
  git config --global user.signingkey ~/.ssh/id_ed25519.pub
  git config --global commit.gpgsign true
  ```

- **Disclose AI help** with the `Assisted-by: <tool> (<model>)` trailer, for example `Assisted-by: Antigravity (gemini-4-neon-high)`. Never name an AI in `Co-authored-by`. See [AI assistance](#ai-assistance).

- **Never use `--no-verify`.** If a hook refuses a commit, fix the cause.

## Pull requests

- **One pull request is one change.** Keep it within the limits under [Size](#size).
- **The title is a Conventional Commit.** It becomes the commit subject on `main`. CI checks it.
- **Open it as a draft** and fill in the template. Mark it ready when the gates pass.
- **Dependent changes are a stack:** one pull request per layer, each based on the branch below it. GitHub's [stacked pull requests](https://docs.github.com/en/pull-requests/get-started/about-stacked-prs) keep the layers rebased.
- **Update a branch by rebase.** Never merge the base branch into it.
- **Keep private data out:** no device `UDIDs`, Apple Developer Team IDs, home paths, or private scans in issues, pull requests, or logs.

Run the gates before you ask for review, and paste the commands with their exit statuses into the pull request:

```bash
nix flake check --no-write-lock-file --offline
nix develop --offline --command m-check
nix develop --offline --command m-pdfa
nix develop --offline --command m-env-doctor
```

When you touch mobile, sync, or model code, also run the matching target check (`m-ios`, `m-android --skip-diffoscope`, `m-services e2e`, or `m-train parity --count 32`). CI runs `nix flake check`, a secret scan, the title check, and the sign-off check on Linux. Maintainers run the macOS, iOS, and device gates.

## Size

A reviewer finds fewer defects per line as a change grows. CI enforces the hard limits below.

- **Aim for 200 changed lines or fewer**, and try to stay under 400 lines and under 10 to 20 files.
- **Hard ceiling: 1,000 changed lines** per pull request and per commit.
- **Commit count ceiling: 20 commits** per pull request (a local anti-noise cap, not a research threshold).
- **Changed lines are additions plus deletions.** Tests and documentation count, and they belong in the pull request of their change.
- **Three things do not count:** a deleted file, a rename, and a file that `.gitattributes` marks as generated.
- **A larger change is a stack** of pull requests within the limits. Each layer passes the gates alone.
- **Keep cross-platform interfaces compiling.** A breaking Rust, Swift, and Kotlin FFI change lands in one pull request, with `m-ios` and `m-android` output pasted in.
- **One exception: a stack that lands together.** A breaking FFI change can span a stack that lands in a single merge, from its top pull request. Each layer that leaves a mobile app behind names the layer that updates it, and the check of that app can fail until then. The top layer carries the `m-ios` and `m-android` output. Never land or revert only part of such a stack.
- **From a fork,** agree on the split in an issue first. A stack needs branches in this repository, so send one layer at a time.
- **A mechanical change can exceed the limit.** Examples are a rename across the tree and a formatter run. A maintainer other than the author adds the `size-exempt` label and states the reason in the approving review.
- **A pull request that changes a limit changes nothing else.** It touches only the check, `.gitattributes`, and this section.

### Why these limits

The evidence supports small changes. It does not prove an exact number, so each limit is a choice that the maintainers made from it.

- **200 to 400 lines (target):** [SmartBear's Cisco case study](https://static1.smartbear.co/support/media/resources/cc/book/code-review-cisco-case-study.pdf) covers 2,500 reviews of 3.2 million lines. It advises a review of under 200 lines, and never over 400. Its reviewers found fewer defects per line in larger reviews. SmartBear sells review tools, and the study is not peer-reviewed.
- **Time to read:** An [IEEE TSE 2009 study](https://doi.org/10.1109/TSE.2009.27) of 617 programs measured review speed, not size. Code reviews at 200 lines per hour or less removed 56% to 57% of the defects. Faster ones removed 45% to 47%. The reviewers checked their own code.
- **Small changes as a norm:** An [ACM ESEC/FSE 2013 study](https://doi.org/10.1145/2491411.2491444) found small median changes: 44 lines in Android and at AMD, 78 in Chrome. An [ICSE-SEIP 2018 study](https://doi.org/10.1145/3183519.3183525) of 9 million Google reviews found a median of 24 lines.
- **10 to 20 files (guidance):** An [IEEE/ACM MSR 2015 study](https://doi.org/10.1109/MSR.2015.21) covers about 1.5 million Microsoft review comments. The share of useful comments drops as the file count grows, and the study names no threshold. In the [2018 Google study](https://doi.org/10.1145/3183519.3183525), about 90% of changes touch fewer than 10 files. The upper bound of 20 is a local choice.
- **1,000 lines (hard ceiling):** [Google's `Small CLs` guide](https://google.github.io/eng-practices/review/developer/small-cls.html) calls 1,000 lines "usually too large." That guide counts whole-file deletion as roughly one line, keeps tests with code, and forbids breaking the build. [Kubernetes Prow's `size` plugin](https://github.com/kubernetes-sigs/prow/blob/main/pkg/plugins/size/size.go) sets `size/XXL` at 1,000 changed lines while ignoring `linguist-generated` files. This repository also enforces a 1,000-line file ceiling in `lefthook.yml`.
- **Coherent commits:** An [ACM ESEC/FSE 2018 study](https://doi.org/10.1145/3236024.3236080) asked what makes a change easy to review. Three factors stood out: the description, the size, and the commit history. The developers it interviewed asked for self-contained commits with clear messages.
- **AI-assisted development:** The [Google Cloud DORA survey (2025)](https://services.google.com/fh/files/misc/2025_state_of_ai_assisted_software_development.pdf) has 4,867 respondents. In teams that work in small batches, AI helped product performance more and reduced friction. Two ACM MSR 2026 studies looked at pull requests from AI agents. In [the first](https://doi.org/10.1145/3793302.3793615), size explained most of the difference in issue counts between agents. In [the second](https://doi.org/10.1145/3793302.3793561), larger changes were less likely to merge.
- **Quality, not merge speed:** An [IEEE/ACM MSR 2022 study](https://doi.org/10.1145/3524842.3528448) covers 845,316 GitHub pull requests. It found only a weak relation between size and time to merge. These limits aim at better reviews, not faster ones.

## Review and landing

- A maintainer who did not push the last commit approves the pull request.
- Answer review findings with new commits. They disappear on landing, so rewrite history during review only to meet the limits under [Size](#size).
- Pull requests land by **Squash and merge**: one commit per pull request, signed by GitHub, and `main` stays linear. Nobody pushes to `main`.
- The sign-off check on your commits is the record of the DCO. The squashed commit keeps the pull request title and its number.
- To undo a landed pull request, revert its commit in a new pull request.

## AI assistance

AI tools are welcome here, and the maintainers use them. These rules keep a person answerable for every contribution. They apply to maintainers too.

- **You are the author.** You have read and run the change, and you can explain every line without the tool. Only you add `Signed-off-by`.
- **Disclose it everywhere.** A commit carries the `Assisted-by` trailer from [Commits](#commits). A pull request description, issue, review, or comment that an AI helped write ends with the same line. You have read that text, you vouch for it, and you answer follow-up questions yourself.
- **No autonomous agents.** An agent does not open issues or pull requests, post comments, or answer review questions on its own. An agent that works for a maintainer opens drafts and never merges.
- **Quote pasted output.** Put AI output in a short quote block, say that it is AI output, and add your own note on why it matters.
- **Translation and grammar help is fine.** For a translation, include your original text.
- **Security reports:** reproduce the finding yourself before you report it.
- **No AI-generated images, audio, or video.**

Maintainers can hide or close AI output that nobody disclosed or reviewed. Maintainers can block an account that repeats the violation.

An agent also reads [`AGENTS.md`](AGENTS.md) for the invariants of the codebase.

## Maintainers and roles

| Role | Who | Can do |
| :--- | :--- | :--- |
| Contributor | Anyone | Open issues, and send pull requests from a fork. |
| Maintainer | The accounts in [`.github/CODEOWNERS`](.github/CODEOWNERS) | Triage issues, review, approve, and land pull requests, and moderate under the Code of Conduct. |
| Admin | The owners of the `sealambda` organization | Change repository settings and secrets, and publish releases. |

Maintainers decide by agreement in the pull request or issue. A change to an invariant needs an accepted decision record. The maintainers can invite a contributor with a record of sound pull requests and reviews to join them.

## Licensing and dependencies

- First-party source is under the [Mozilla Public License 2.0](LICENSE). Every new source file starts with the SPDX header line for `MPL-2.0`. Register a file that cannot hold a header in [`REUSE.toml`](REUSE.toml). `reuse lint` checks both.
- Before you add a crate, a Gradle or Python dependency, a dataset or a model, read [Clean-Room Provenance and Budgets](docs/reference/cleanroom-provenance-and-budgets.md). [`deny.toml`](deny.toml) holds the allowed licenses and the banned crates, and [ADR-0007](docs/decisions/0007-mpl2-dco-osi-purity-and-cleanroom-ml.md) explains why.
- Never commit model weights, built apps, or signing material. The `pre-commit` hook blocks them.
- A Gradle dependency change updates `apps/android/gradle/verification-metadata.xml`.

## Code and documentation

- Prefer deleting code to adding a wrapper. Respect the crate layers in [Workspace and FFI](docs/reference/workspace-and-ffi.md).
- Do not silence a linter inline. The gates reject suppression comments.
- Do not add compatibility code for older platform versions. [`AGENTS.md`](AGENTS.md) invariant 10 states the supported ones.
- Documentation follows [Diátaxis](docs/README.md) and describes what exists now. Plans are issues.
