# Before opening an EmuPilot PR

Keep Rust primary. For every PR, fetch the intended target and run
`bash experimental/pre-pr.sh origin/develop` with the actual target ref before
opening the PR. Review [the parity process](experimental/README.md) and give
Steven the gap analysis first. Summarize affected behavior, missing Blood
coverage, failed or unrun comparisons, and release impact. Include the gaps
and verification in the PR description. Rerun after changes. A matching
manifest or passing sample comparison alone does not prove application parity.

Keep Blood code and benchmark helpers under `experimental/`. Ship them only
as clearly named experimental benchmark archives, separate from application
installers, signing, update discovery and production dependencies.

Use rolling stable Rust and latest Blood. Keep every repository check free of
diagnostics, including warnings and advice. Fix findings without suppressions.

Match each platform’s Rust workstation layout in Blood. Keep the same tool
positions, pane sizes, spacing, visibility, navigation and resize behavior.
Confine Blood identity to color, icon artwork and text in existing controls
and the window title. Do not add branding rows, rails or overlays. Report
any remaining layout or interaction differences in the pre-PR gap analysis.

# Link pull requests to the planning board

Work is planned on the EmuPilot board, where cards have IDs such as `EMUPILOT-12`.
When a PR finishes a card, write `Fixes EMUPILOT-12` in its description. The card
moves to Done when the PR merges into `develop`. Use `Refs EMUPILOT-12` when the PR
only does part of it. Never make up an ID. If there is no card, leave it out.

Cards with the Roadmap label are public. Keep private details out of them.
