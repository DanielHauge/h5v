# Maintainer release guide

Releases have three stages: **CI**, **Prepare release**
(`.github/workflows/release.yml`), then **Publish prepared release**
(`.github/workflows/publish.yml`). After CI passes, dispatch preparation once
from `main` with no inputs. Preparation validates and freezes a candidate;
a separate publication run starts automatically and promotes those same inputs.

## First setup

- Review the pipeline changes and **commit them manually**, then merge them to
  `main` before dispatching.
- Configure required CI checks in the repository's branch protection or ruleset.
  These external gate settings are not configured by the workflow code.
- Enable native GitHub **immutable releases** for the repository before
  promotion. This is a prerequisite for durable recovery without the original
  Actions artifact; checksum checks alone do not make a mutable release
  immutable. Follow GitHub's
  [immutable releases documentation](https://docs.github.com/en/code-security/concepts/supply-chain-security/immutable-releases).
  This guide does not imply that the setting is already enabled, and the
  preparation workflow does not enable it.
  In repository **Settings → General → Releases**, select **Enable release
  immutability**. It applies to future releases, not existing ones.
  Publication preflights the repository setting and requires
  the published release to report that it is immutable. Drafts remain mutable
  until publication; only a published immutable release is trusted for
  artifact-independent recovery.
- Provide `RELEASE_SETTINGS_READ_TOKEN` for the GitHub promotion job: a
  fine-grained PAT or GitHub App token restricted to this repository with
  **Administration: read**. It checks the immutability setting only; it does
  not create releases or change settings. The regular `GITHUB_TOKEN` cannot
  perform this administrative read. Do not grant Administration write.
- To ensure promotion can recover after `main` advances and workflow files
  change, configure `RELEASE_PROMOTION_TOKEN` in the protected `release`
  environment: a fine-grained PAT restricted to this repository with
  **Contents: write** and **Workflows: write**. It is separate from the required
  `RELEASE_SETTINGS_READ_TOKEN` and is used only for tag and draft mutations
  for the exact frozen candidate. It is optional when GitHub permits those
  writes with `GITHUB_TOKEN`. Repository rules still apply.
- Provide `CARGO_TOKEN` for crates.io and `AUR_SSH_PRIVATE_KEY` for the AUR
  package. AUR publication also requires `AUR_KNOWN_HOSTS`: an independently
  verified SSH `known_hosts` entry for `aur.archlinux.org`. Restrict these
  credentials to the publication jobs that need them.
  Obtain the current official SSH host-key fingerprints through the
  [AUR authentication documentation](https://wiki.archlinux.org/title/AUR_submission_guidelines#Authentication)
  and [official AUR site](https://aur.archlinux.org/), using trusted HTTPS.
  Compare the candidate key's fingerprint (`ssh-keygen -lf aur_known_hosts`)
  against the independently published fingerprint before saving that entry as
  `AUR_KNOWN_HOSTS`. Raw `ssh-keyscan` output does not authenticate a server:
  never trust it without this independent comparison, including after a key
  rotation.
- Allow the publication workflow's declared `GITHUB_TOKEN` permissions:
  Actions read access for candidate retrieval and contents write access for
  release tags/assets, repository manifests, and the Pages branch. Validation
  and preparation do not need publication credentials. Automatic handoff does
  not need a PAT; the existing immutability read token is still required.
- All five publishing jobs (`github`, `crates`, `manifests`, `aur`, and `site`)
  use the environment named **`release`**. Configure that environment's
  deployment branch policy to allow only `main`, and configure protection
  rules and publication secrets in repository settings. Required reviewer
  approval is recommended and still applies to automatic publication. Merely
  naming an environment does not enable approval. The read-only input-loading
  job is not a publisher.
- Choose a repository policy for automated Homebrew/Scoop manifest updates.
  Branch protection may reject the workflow's direct updates; arrange an
  explicitly permitted automation path or handle the updates through the
  repository's review policy. Do not disable required checks just to retry a
  release.

## Validate locally

From the repository root, with the pinned Rust toolchain and
[native build dependencies](./installation.md#build-from-source) installed:

```bash
bash scripts/check.sh
python3 -B -m unittest discover -s scripts -p 'test_*.py'
python3 -B -m unittest discover -s tests -p 'test_install_sh.py'
```

`check.sh` runs formatting, locked workspace checks/tests, strict Clippy,
packaged-source installation verification, and installer tests. The explicit
Python commands are useful when changing release helpers or installers; the
full check also includes them. Site validation is a separate CI check.

Local checks are not evidence that every platform installer works or that
anything has been published. Inspect the preparation platform jobs and the
individual publication jobs.

## Start a release

1. Wait for CI on the intended `main` revision to pass.
2. In Actions, run **Prepare release** on branch `main` with no inputs, or use:

   ```bash
   gh workflow run release.yml --ref main
   ```

3. Inspect the captured `source_sha` and the preparation result. Preparation
   stages the derived version in frozen source without committing a version
   bump or creating a public tag or release. The tag will point to the original
   source commit, not to the staged source.
4. If a candidate was prepared, record the successful preparation run ID and
   attempt. The final candidate is the immutable Actions artifact
   `release-candidate-RUN_ID-RUN_ATTEMPT`, not an intermediate platform
   artifact. Follow the separate **Publish prepared release** run for approval
   and destination results.

Preparation uses git-cliff and Conventional Commits to derive the next stable
SemVer from the highest published stable version tag (`vX.Y.Z`). An existing
stable baseline is required, and the source commit must descend from it.
Features bump the minor version, fixes bump the patch version, and breaking
changes bump the major version even from `0.x`, preserving the legacy bump
policy. Generated manifest-maintenance commits are ignored. With no eligible
changes, preparation explicitly stops before building and there is no release
to publish.

Publication jobs proceed only after preparation has successfully validated,
packaged, and checked the candidate on all platforms. The completion handoff
binds publication to the exact successful preparation run, attempt, and
source commit. There is no tag-triggered release step: pushes made with
`GITHUB_TOKEN` do not trigger a new tag-push workflow. Do not add a tag-push
trigger when configuring the promotion token.

If preparation fails, choose **Re-run all jobs**, not only failed jobs, or make
a fresh preparation dispatch. Intermediate artifacts include the run attempt;
failed-job-only reruns cannot find the earlier attempt's source/platform
artifacts. Re-running all jobs uses the original workflow revision; a fresh
dispatch from `main` is needed to pick up a pipeline fix. Review the new attempt
or newly captured source SHA. No version is consumed before promotion:
preparation does not create a public tag or publish a crate.

The candidate contains `release-manifest.json`, `release-source.tar.gz`,
release notes, the full frozen `CHANGELOG.md`, the two versioned `.crate`
archives, platform archives and installers with checksum sidecars, and
`package-manager-assets.tar.gz`. The manifest records the repository,
version/tag, baseline tag and commit, source and workflow SHAs, preparation
run/attempt, toolchain, and SHA-256 inventory. Publication validates this
identity against the successful preparation run rather than trusting an
arbitrary uploaded manifest. The GitHub release uses the frozen notes and
ships the full changelog for the site; neither is regenerated on retry.

CI cancels superseded validation runs to avoid wasting work. Publication is
non-cancelling and serialized independently for each destination across
versions; an unrelated validation run must not cancel publication.

## Publication runs and destinations

**Publish prepared release** automatically promotes the candidate to `all`.
For manual recovery, dispatch it from `main` with **exactly one** selector:

- `prepare_run_id`: a successful preparation run. Supply `prepare_run_attempt`
  with the original attempt number for exact draft recovery.
- `release_tag`: a complete, published immutable stable release tag, including
  `v`, such as `v1.2.3`; used for destination recovery from durable release
  assets.

`destination` is one of `all`, `github`, `crates`, `manifests`, `aur`, or `site`.
Manual promotion before publication completes must use the preparation run
selector with `all` or `github`.

| Destination | Effect |
| --- | --- |
| `github` | Creates the tag at the frozen source SHA and publishes the release assets and durable recovery inputs. |
| `crates` | Publishes `h5v-macros` first, waits for registry availability, then publishes `h5v` from the frozen versioned source. |
| `manifests` | Updates this repository's Homebrew formula and Scoop manifest using prepared files. |
| `aur` | Updates the AUR package using the prepared `PKGBUILD` and `.SRCINFO`. |
| `site` | Builds and deploys current trusted `main` documentation/tooling, bound to the selected latest stable release and its frozen changelog when present. |
| `all` | Promotes GitHub assets first, then runs the other destinations independently. |

GitHub publication must succeed and verify immutability before downstream
publication starts. Package-manager manifests, AUR, and the site consume the
GitHub download links. A site/AUR/manifest failure does not block crates.io
publication. WinGet manifests are generated release materials only; this
workflow does not submit them upstream. The Debian package is a downloadable
`.deb` asset, not an apt repository.

The site, repository manifests, and AUR package are mutable destinations and
accept only the latest stable release; older releases must not overwrite their
current state. The site uses current trusted `main`, not the candidate's old
documentation or publisher code, and verifies its rendered release links.
The prepublication site check validates structure and internal links; it does
**not** prove that the new release or its downloads are remotely available.
Inspect the postpromotion site result as well.

Crates.io versions are immutable, per-version records. An older version's
`crates` destination can be recovered even after a newer release is published,
provided the frozen inputs and expected package checksums match. This is not
permission to replace an existing crate version with different bytes.

## Recover a failed destination

There is **no global rollback**. Successful destinations remain published when
another fails. Inspect the failed job, repair only the pipeline if appropriate,
merge the repair to trusted `main`, and make a **fresh dispatch**:

```bash
gh workflow run publish.yml --ref main \
  -f release_tag=v1.2.3 -f destination=crates
```

Choose the failed destination rather than repeating unrelated work. A fresh
dispatch executes repaired publisher workflows/helpers from trusted `main`;
the application source, version, archives, and checksums remain those of the
original candidate. GitHub's **Re-run jobs** uses the original workflow revision
and is not the way to pick up a pipeline fix.

If GitHub publication failed before publishing the release, retry with the
**original `prepare_run_id` and exact `prepare_run_attempt`** and
`destination=github` (or `all`), not `release_tag`. This built-in recovery path
requires the original candidate artifact to remain available:

```bash
gh workflow run publish.yml --ref main \
  -f prepare_run_id=123456789 -f prepare_run_attempt=1 -f destination=github
```

After `main` advances and workflow files differ, GitHub's
[workflow-scope enforcement](https://blog.github.com/changelog/2023-11-02-github-actions-enforcing-workflow-scope-when-creating-a-release/)
can reject tag or release creation at the older frozen SHA with `GITHUB_TOKEN`.
If that happens, configure or fix `RELEASE_PROMOTION_TOKEN` and retry with
the same preparation run and attempt. Do not rebuild or tag current `main`
instead.

Complete GitHub publication before attempting tag-based recovery. Previously
published immutable releases with complete recovery assets can still be
recovered by tag, including those prepared before `CHANGELOG.md` was added to
the candidate. Recovery of destinations from a published release does not
need `RELEASE_PROMOTION_TOKEN`.

If publication reports that the candidate is stale or its baseline changed,
inspect the actual GitHub release and destination results before preparing
again. If an unfinished or unclaimed draft or tag blocks a release, recover the
exact candidate where possible; otherwise stop for maintainer review. A new
preparation does not resolve that conflict.

Retries may upload missing assets and accept already-present data only when
the exact expected digests match. Enforce the expected checksum for each
published crate as well. A tag/source mismatch or checksum conflict fails
closed: do not overwrite assets, move tags, rebuild application binaries, or
recalculate the version to force a retry. A pipeline-only repair does not
require a new application version; bad application bytes require a new version
and a newly prepared candidate.

### Retention and incomplete promotion

The final preparation candidate is retained for **30 days**; intermediate
source, crate, and platform artifacts are retained for **7 days**. A promotion
can create the public tag and then fail while uploading a draft's assets.
An incomplete draft is not an immutable published release, and automatic
recovery is not guaranteed beyond the original candidate's retention window.

Before that candidate expires, complete promotion or preserve the **complete
original candidate** for reviewed operator-assisted recovery. For example,
replace `RUN`, `ATTEMPT`, and the backup path:

```bash
gh run download RUN --name release-candidate-RUN-ATTEMPT --dir /safe/backup
```

This command extracts the artifact's files; it does **not** save the original
artifact ZIP. Also preserve that original ZIP through authenticated artifact
download, its recorded digest and artifact/run/attempt identity, the manifest,
and every payload and checksum sidecar. An extracted directory alone is not a
complete archive-identity backup. Keep these exact inputs in durable storage.

The built-in dispatcher still requires the live original Actions candidate
for draft recovery. Downloading a backup does not make it an accepted selector
input, and neither a failed-job rerun nor a new preparation attempt repairs an
expired original candidate.

If the candidate expires while its tag or incomplete draft exists, **stop
automatic recovery and require maintainer review** using the preserved exact
inputs. Do not prepare that same version from new source, move or delete the
tag, or overwrite assets to bypass the conflict. Without the preserved bytes,
the same candidate identity cannot be guaranteed by reconstruction.

If **no tag or draft was ever created**, an expired unpromoted candidate can
instead be prepared again; review the new run and captured source SHA. Do not
substitute unrelated artifacts.

Once an **immutable release is published** with its complete manifest, frozen
source, packages, and recovery assets, `release_tag` recovery no longer depends
on the original Actions artifact's availability. It still authenticates against
the successful original preparation run and attempt metadata: **do not delete
that original preparation run**, even after its Actions artifacts expire.

For end-user installation paths, see [Installation](./installation.md).
