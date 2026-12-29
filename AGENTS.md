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
