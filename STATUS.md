# Linux isolated desktop trial

Based on upstream 3beb0fc (only README changes since v0.2.0). See README for the restricted daemon interface.

- A managed Xvfb login and a single file-transfer text operation were checked on Ubuntu 24.04 with WeChat 4.1.13.29. The UI accepted the request and a fresh search returned one matching item. Delivery to a second device was not verified.
- The final process-start, mixed-account and last-moment checks were built and tested offline after the initial daemon had started. A new managed login is needed to exercise the final build.
- Rust 1.100.0, cargo test --locked --offline --all-targets -- --test-threads=1: 111 passed, 4 ignored. Rechecked 166 locked archives. Remaining OSV notices concern maintenance of zvariant, zvariant_derive and zbus_names. Follow the upstream AT-SPI migration to zbus 6.
