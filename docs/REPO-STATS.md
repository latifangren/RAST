# Repository stats

[Repository stats](../.github/workflows/repo-stats.yml) runs daily at 04:23 UTC
(GitHub may delay scheduled jobs) and can also be run manually. It commits the
GitHub Traffic SVG badges (`clones.svg` and `views.svg`) to a dedicated
`repo-stats` branch. It never pushes to the default branch. Do not merge the
stats branch.

The README labels upstream activity separately from the fork's CI and last
commit. The fork's optional traffic badges are not displayed until the
`repo-stats` branch is populated and their links are added to the README.

## Enable on the fork

1. Confirm Actions is enabled and repository rules allow the workflow's built-in
   token to create and update `repo-stats`. The workflow requests `contents: write`
   for that publication step. No personal write token is needed for publication.
   Set the repository Actions variable `RAST_ENABLE_REPO_STATS` to `true`;
   otherwise the workflow skips publication, including manual runs.
2. For the traffic badges (`clones.svg` and `views.svg`), create a fine-grained
   personal access token scoped only to this repository with **Administration: read**.
   The account must have push access to the repo. Save it in
   **Settings → Secrets and variables → Actions** as `RAST_TRAFFIC_TOKEN`. Use
   an expiry date and rotate it before expiry. Do not add the token to a commit,
   workflow file, or PR comment.
3. Select **Actions → Repository stats → Run workflow** on the default branch.
   The first successful run updates `repo-stats` and publishes the SVGs.
   GitHub's image cache can briefly delay visible updates.

## What the badges count

| Badge | Source | Definition |
| --- | --- | --- |
| Stars / Forks / Watchers / Contributors / Last commit | Shields.io (live) | Public GitHub repository metadata. |
| Downloads | Shields.io (live) | Cumulative GitHub release download counts across all published release assets. |
| Clones (14d) | `repo-stats` branch | GitHub Traffic's rolling 14-day aggregate `count` and `uniques` from the [clones endpoint](https://docs.github.com/en/rest/metrics/traffic#get-repository-clones). Pending without `RAST_TRAFFIC_TOKEN`; unavailable if the API returns an error. |
| Repo views (14d) | `repo-stats` branch | GitHub Traffic's rolling 14-day aggregate `count` from the [page views endpoint](https://docs.github.com/en/rest/metrics/traffic#get-page-views). Pending without `RAST_TRAFFIC_TOKEN`; unavailable if the API returns an error. |

The traffic badges do not measure use of a RAST installation. The public
`repo-stats` branch stores only the rendered SVG badges and no visitor
identifiers or raw Traffic response history.
