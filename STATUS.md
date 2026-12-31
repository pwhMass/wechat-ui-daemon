# Linux isolated desktop trial

Based on upstream 3beb0fc (only README changes since v0.2.0). See README for the restricted daemon interface.

- 2027-01-01 Sender lookup now stops starting probes after 15 seconds, checks viewport margins and handles delayed or upward-opening menus. Changed rows abort the snapshot.
- 2027-01-01 The read-only desktop helper can report group display names from accessible avatar menus for up to ten visible rows. Live verification returned four names. No menu action is selected.
- 2026-12-31 Optional account-bound reader-all enables read-only title lookup and exact chat selection. Duplicate visible matches fail closed. Live group history and title lookup succeeded. Sender permissions are unchanged.
- Single-use group grants bind the account, exact title, sorted member labels, message and expiry. One live UI readback matched exactly once. The grant was removed. Delivery to other devices remains unverified. The final marker and same-name safeguards were tested offline.
- History now delegates both sources to chat-reader. The WSL reader protocol admits only status, sidebar titles and verified message reads. The live repository and chat-reader commands returned identical three-row samples. Thirteen offline Python tests passed. No live sends in this change.
- Repository CLI supports check, stdin-only send and JSON history. Linux UI and chat-reader are separate sources. Live checks covered both sources on the assistant and pinned contact, including a date/offset query. An earlier reader error cleared on retry. Twelve offline Python tests passed.
- The local trusted-contact helper checks the profile ID, single-member panel and sender under the exclusive desktop lock. A live send and exact UI readback succeeded before final panel checks were tightened. The tightened path passed live history checks without sending again. This does not verify delivery. Unknown window layouts, changed pins and incomplete UI state require inspection.
- The managed Xvfb desktop uses display :87. The Windows WPF viewer streams over WSL stdio and holds an exclusive lock. Automatic reads, sends, login inspection and intro cleanup respect the lock. Verified first frame on Windows, contention and release. Tested minimize/restore and ASCII input on a synthetic Xvfb desktop. Windows IME behavior remains unverified.
- Search is restricted to the first localized section at 1x scaling. The older build rejected repeated labels in history and web suggestions. The revised build checks section geometry and stops at the next verified heading. Named contacts via HTTP additionally require a temporary process, start time, name and body permit. A contact attempt consumes the process allowance before drafting.
- Rust 1.100.0, cargo test --locked --offline --all-targets -- --test-threads=1 yielded 116 passed, 0 failed and 4 ignored. Release build installed and checked against the running executable. Two assistant tests and one temporary direct-contact test were accepted and read back once each.

## Earlier trial

- A managed Xvfb login and a single file-transfer text operation were checked on Ubuntu 24.04 with WeChat 4.1.13.29. The UI accepted the request and a fresh search returned one matching item. Delivery to a second device was not verified.
- Rechecked 166 locked archives. Remaining OSV notices concern maintenance of zvariant, zvariant_derive and zbus_names. Follow the upstream AT-SPI migration to zbus 6.
