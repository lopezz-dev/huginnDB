# Third-party code in `huginndb-vpn`

The VPN agent links the following into its binary. HuginnDB itself is MIT; the
app never links any of this (it talks to the agent over standard input and
output), so these licences apply to the `huginndb-vpn` binary alone.

| Component | Version | Licence | Where it comes from |
| --------- | ------- | ------- | ------------------- |
| [OpenVPN 3 core](https://github.com/OpenVPN/openvpn3) | 3.11.8 | **MPL-2.0** (the project offers AGPL-3.0 or MPL-2.0; HuginnDB uses it under MPL-2.0) | git submodule `vendor/openvpn3`, unmodified |
| [OpenSSL](https://www.openssl.org/) | 3.6.5 | Apache-2.0 | vcpkg, linked statically |
| [asio](https://think-async.com/Asio/) (standalone) | 1.32.0 | BSL-1.0 | vcpkg, header-only |
| [LZ4](https://github.com/lz4/lz4) | 1.10.0 | BSD-2-Clause | vcpkg, linked statically |
| [xxHash](https://github.com/Cyan4973/xxHash) | 0.8.4 | BSD-2-Clause | vcpkg, linked statically |
| [tap-windows6](https://github.com/OpenVPN/tap-windows6) `tap-windows.h` | 9.21.2 | MIT (this header is dual GPL-2.0 / MIT) | vcpkg, one header, Windows only; no driver is installed or used |
| [smoltcp](https://github.com/smoltcp-rs/smoltcp) | 0.12 | 0BSD | crates.io |

The versions of the vcpkg libraries above are the ones fixed by `builtin-baseline` in
`vcpkg.json`; the licence text of each is installed next to it under
`vcpkg_installed/<triplet>/share/<port>/copyright`.

## What MPL-2.0 asks of us

MPL-2.0 is a per-file copyleft: a modified OpenVPN 3 source file must be made
available under MPL-2.0 to anyone who receives the binary. We do not modify
any: the core is a submodule at an upstream release tag, and everything
HuginnDB adds is in `shim/` (our own code, MIT), which includes the core's
headers and compiles them unchanged. If a patch to the core is ever needed, it
goes into a fork that is published, not into a local edit.

When the installer starts shipping `huginndb-vpn`, it must carry this notice
and the licence texts above (Apache-2.0 for OpenSSL in particular asks for its
NOTICE).
