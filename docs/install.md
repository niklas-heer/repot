# Installation

[← Overview](../README.md) · [User guide](guide.md)

## Requirements

repot supports Linux and macOS on x86-64 and ARM64. The fuzzy picker is included
in the binary. Git provides authentication, networking and authoritative checkout
operations. GitHub CLI (`gh`) or GitLab CLI (`glab`) is needed for publishing;
`gh` can also supply optional exact merged-PR evidence for safe branch return.

AWS CodeCommit URLs additionally need Git's CodeCommit helper. AWS CLI is needed
only if region selection falls back to `aws configure get region`.

## Homebrew

```sh
brew install niklas-heer/tap/repot
```

To build the current development source instead:

```sh
brew install --HEAD niklas-heer/tap/repot
```

The formula lives in [niklas-heer/homebrew-tap](https://github.com/niklas-heer/homebrew-tap).
It uses the release archives and the SHA-256 hashes published with each release,
and the tap installs and tests every new version on all four platforms before it
is offered. Homebrew also supplies Git.

If you tapped the former `niklas-heer/repot` location, `brew update` migrates the
installation to the shared tap; afterwards `brew untap niklas-heer/repot` removes
the old tap.

## Arch Linux / Omarchy

Set up the signed [`[nheer]` pacman repository](https://github.com/niklas-heer/arch-repo) once:

```sh
curl -fsSLO https://raw.githubusercontent.com/niklas-heer/arch-repo/main/scripts/install-repo.sh
sudo bash install-repo.sh
```

Then install repot with the command for your system:

```sh
omarchy pkg add repot    # Omarchy
sudo pacman -S repot     # Arch Linux
```

Packages and the repository database are GPG-signed (`x86_64`). The package also
installs Git and completions for Bash, Zsh and Fish. See
[niklas-heer/arch-repo](https://github.com/niklas-heer/arch-repo) for manual setup and
key fingerprint verification. On ARM64, use another method on this page.

## Nix

The locked flake builds from source with the pinned Rust toolchain and supplies
Git at runtime.

```sh
nix profile install github:niklas-heer/repot/v0.4.7
nix run github:niklas-heer/repot/v0.4.7 -- --help
```

From a checkout, use `nix build .` or `nix run . -- --help`.

## Prebuilt archives

Download your platform's archive and `SHA256SUMS` from the
[v0.4.7 release](https://github.com/niklas-heer/repot/releases/tag/v0.4.7).

| Platform | Archive target |
| --- | --- |
| macOS Apple Silicon | `aarch64-apple-darwin` |
| macOS Intel | `x86_64-apple-darwin` |
| Linux ARM64 | `aarch64-unknown-linux-gnu` |
| Linux Intel/AMD | `x86_64-unknown-linux-gnu` |

Archives are named `repot-0.4.7-TARGET.tar.gz`. Linux archives need glibc
2.28 or newer, for example Debian 10, Ubuntu 20.04 or RHEL 8.
Verify before extracting. For example, on an Apple Silicon Mac:

```sh
grep '  repot-0.4.7-aarch64-apple-darwin.tar.gz$' SHA256SUMS | shasum -a 256 -c -
tar -xzf repot-0.4.7-aarch64-apple-darwin.tar.gz
mkdir -p ~/.local/bin
install -m 755 repot ~/.local/bin/repot
```

On Linux, select your archive’s line from `SHA256SUMS` and pipe it to `sha256sum -c -`. Ensure
`~/.local/bin` is on your `PATH`. Archives include the README, license, icon and
user documentation, including TOML, KDL and YAML configuration examples and an
agent integration guide. The release also contains aggregate `SHA256SUMS`.

## Build from source

Install [mise](https://mise.jdx.dev/), then:

```sh
git clone https://github.com/niklas-heer/repot
cd repot
mise install rust
mise exec -- cargo install --locked --path .
```

This uses the project's pinned Rust version. For contribution and CI commands,
see [Development](development.md).

## Shell integration

A child process cannot change its parent shell's directory. These wrappers follow
the directory handoff only after a successful repot command. Without a wrapper,
`repot cd` prints the selected path.

### Bash and Zsh

Add the appropriate line to `~/.bashrc` or `~/.zshrc`:

```sh
eval "$(repot shell-init bash)"
# Zsh: eval "$(repot shell-init zsh)"
```

### Fish

Add this to `~/.config/fish/config.fish`:

```fish
repot shell-init fish | source
```

### Nushell

Generate a file once from Nushell:

```nu
^repot shell-init nu | save --force ($nu.default-config-dir | path join "repot.nu")
```

Then add this line to `config.nu` and start a new shell:

```nu
source repot.nu
```

Regenerate the file after upgrading repot to pick up wrapper changes.

Nushell treats a non-zero exit as an error, so a report command that exits 3 (review
needed) stops a script. Read the exact status with `repot status --json | complete`.
Commands that can change directory (`cd`, `clone`, `new`, `publish`, `adopt`,
`create`, `migrate`, `trash restore`) are wrapped: they stay attached to the
terminal, and with `--json` they return the report as a value that `let` can
capture. Put global options such as `--manifest` after the subcommand
(`repot cd --manifest PATH query`). Every other command runs the binary directly.

### Completions

`repot completions bash`, `zsh`, `fish` or `nu` prints the corresponding completion
script. Save and load it using your shell's normal completion convention. For
example, in Bash:

```sh
eval "$(repot completions bash)"
```

Tab also completes repository names for the query of `repot cd` (and `jump`),
`info`, `open` and `rm`. The names come from `repot list --unique`, a local listing
that never touches the network; if it fails, no names are offered and nothing is
printed. Global `--manifest` is not used for these names.
