# Reviewed RustSec maintenance advisories

Reviewed: 2026-10-31; re-audited 2026-12-09, 2026-12-27 and 2027-01-01. This file documents the one **informational, unmaintained** advisory temporarily excluded from the failing-on-warnings dependency checks. No known vulnerability is excepted. All seven vulnerabilities found in the 2026-10-26 main audit are addressed by patch-level Cargo.lock upgrades: ctutils 0.4.4, rustls 0.23.46, rustls-webpki 0.103.16, webpki-roots 1.0.10 and tokio 1.53.3 (which also addresses its previous unsound warning).

The 2026-12-09 re-audit cleared eleven new vulnerabilities and six denied warnings without adding exceptions: rmcp 3.13.0 (RUSTSEC-2026-0457, -0461, -0462), serde_json 1.0.157 (RUSTSEC-2026-0649, -0650, -0659), url 2.5.9 (RUSTSEC-2026-0592), quinn-proto 0.11.19 (RUSTSEC-2026-0523, -0524), quinn-udp 0.5.16 (RUSTSEC-2026-0538), rusqlite 0.41.1 with libsqlite3-sys 0.39.1 / SQLite 3.54.1 (RUSTSEC-2026-0459), rustix 1.1.6 (unsound RUSTSEC-2026-0486), and unyanked serde 1.0.230 and pin-project-lite 0.2.19. The unmaintained chrono (RUSTSEC-2026-0543) was removed from the graph: rmcp's chrono feature is disabled, uiautomation 0.25.3 no longer depends on it, and the MCP task timestamps use a small std-only RFC 3339 formatter.

The 2026-12-27 re-audit moved the D-Bus integration to zbus 6.9.0. That fixes RUSTSEC-2026-0724, where one message could stop a program from reading its D-Bus connection, and removes the exceptions for zvariant, zbus_names and zvariant_derive (RUSTSEC-2026-0370, -0371, -0372), which are no longer in the graph. The live X11, Wayland, GNOME and Plasma tests of the approval card and the portal tests cover the new version.

The 2027-01-01 re-audit updated zbus to 6.12.0. That fixes RUSTSEC-2026-0740, where one message could end the connection or use up memory, and RUSTSEC-2026-0752, a deadlock in services that register objects while they answer calls, which Semwright does not do. No exception was added.

The project declares Rust 1.89 as its minimum supported version (raised from 1.88 on 2026-12-09 because rusqlite 0.41 requires it). The tracked dependency below requires a deliberate, tested migration, not a blanket audit disablement.

| RustSec | Dependency | Reason and removal criterion |
| --- | --- | --- |
| RUSTSEC-2024-0449 | unsafe-libyaml 0.2.11 via serde_yaml_ng | Bounded recipe and skill frontmatter parsers use the old library transitively. Replace with a maintained safe-Rust YAML parser, including compatible validation and negative-test coverage, before removing this exception. |

This exception is intentionally **advisory-ID-specific**, listed in both `deny.toml` and the security workflow's `cargo audit --deny warnings` command. The audit must continue to fail for any unexcepted warnings, yanked dependencies or vulnerabilities, including future advisories affecting the same crates.

Review this exception before the next Semwright toolchain/MSRV upgrade; do not treat a green CI result as proof that an unmaintained dependency is safe. Upgrades of the YAML parser or D-Bus stack require their own conformance tests and cannot be silently folded into a lockfile security patch.
