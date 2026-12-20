# Local rootless Podman check

On Linux with local rootless Podman and `just`, run `just podman-headless`.
This uses the release in `rust-toolchain.toml` to build and test
`salt-line-sim`. It fetches locked Cargo dependencies in a private build
network and disables networking for the tests. It doesn't mount the checkout,
home directory, devices or sockets. Keep Godot, GUI, GPU, audio, and device
checks native.

`time just podman-headless` includes the base image pull and Cargo downloads
on a cold machine. Repeat on the same machine for a warm measurement: the base
image and `saltline-headless-registry` build cache can be reused, but tests
are recompiled and run every time. The cache lives in local rootless Podman
storage; nothing is pushed. The recipe does not change cache retention.
