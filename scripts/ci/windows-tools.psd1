# Tool manifest for scripts/ci/windows-preflight.ps1 (PowerShell data file, literals only).
#
# Per tool:
#   Name          tool name used with -Require; also the directory under GW_TOOLS_DIR
#   Kind          zip | tarxz (downloaded archive), rustup (toolchain and targets), vs (detect only)
#   RequiredIf    feature name; the tool is only needed when -Require lists that feature
#   VersionSource where the wanted version comes from:
#                   env:<KEY>           ci/tool-versions.env
#                   file:<path>         first line of a file (.node-version)
#                   packagemanager:<n>  web/package.json packageManager "<n>@<version>"
#                   toolchain           channel in rust-toolchain.toml
#                   psd1                the Version field below
#   Url           download template; {version} and {arch} are substituted
#   Arch          maps the runner architecture (x64 or arm64) to the {arch} token
#   StripRoot     the archive holds one top-level directory whose contents are installed
#   PathDirs      directories (relative to the install dir) prepended to PATH
#   Probe         executable (relative to the install dir) and ProbeArgs print the version;
#                 ProbePrintsVersion = $false when the probe only needs to exit 0
#   Sha256        version -> architecture -> SHA256 of the downloaded file; a missing entry
#                 for the wanted version fails the preflight before any download
#
# Bumping a tool: change its pin (ci/tool-versions.env, .node-version, web/package.json or
# the Version field here), add the new version to Sha256 using the hash the publisher lists
# (see the Source comment of the tool) and keep the old entry until nothing references it.
@{
	Tools = @(
		@{
			Name = "rust"
			Kind = "rustup"
			VersionSource = "toolchain"
			Targets = @("x86_64-pc-windows-msvc", "aarch64-pc-windows-msvc")
			Components = @("rustfmt", "clippy")
		},
		@{
			Name = "msvc-x64"
			Kind = "vs"
			Component = "Microsoft.VisualStudio.Component.VC.Tools.x86.x64"
		},
		@{
			Name = "msvc-arm64"
			Kind = "vs"
			Component = "Microsoft.VisualStudio.Component.VC.Tools.ARM64"
		},
		@{
			# Source: SHASUMS256.txt next to the download on nodejs.org
			Name = "node"
			Kind = "zip"
			VersionSource = "file:.node-version"
			Url = "https://nodejs.org/dist/v{version}/node-v{version}-win-{arch}.zip"
			Arch = @{ x64 = "x64"; arm64 = "arm64" }
			StripRoot = $true
			PathDirs = @(".")
			Probe = "node.exe"
			ProbeArgs = @("--version")
			Sha256 = @{
				"26.15.0" = @{
					x64 = "879421a4c4fc4c77a55c8e12ac1e1dadb3c4d4a52292d89d86a853468ba97f53"
					arm64 = "bc314197252db356d936f0e3d9c5e6f7fe3440769d1e34360994dae99cbdf32b"
				}
			}
		},
		@{
			# Source: GitHub release asset digest (x64 re-hashed from the download)
			Name = "pnpm"
			Kind = "zip"
			VersionSource = "packagemanager:pnpm"
			Url = "https://github.com/pnpm/pnpm/releases/download/v{version}/pnpm-win32-{arch}.zip"
			Arch = @{ x64 = "x64"; arm64 = "arm64" }
			StripRoot = $false
			PathDirs = @(".")
			Probe = "pnpm.exe"
			ProbeArgs = @("--version")
			Sha256 = @{
				"12.29.0" = @{
					x64 = "0b8b9573e705d006127853a4cc4f8214d549e112600ad07d0ac2041e2a197adb"
					arm64 = "ef9a467d5ef60e5c35cbeb7a940466b5f2f82adb62580d4af88903bb1dfc19fa"
				}
			}
		},
		@{
			# Source: GitHub release asset digest
			Name = "pwsh"
			Kind = "zip"
			VersionSource = "psd1"
			Version = "7.7.1"
			Url = "https://github.com/PowerShell/PowerShell/releases/download/v{version}/PowerShell-{version}-win-{arch}.zip"
			Arch = @{ x64 = "x64"; arm64 = "arm64" }
			StripRoot = $false
			PathDirs = @(".")
			Probe = "pwsh.exe"
			ProbeArgs = @("--version")
			Sha256 = @{
				"7.7.1" = @{
					x64 = "8f4c3878c8da9a5a599c23294fd585ab3c4269a4ec140cf18b7904cdca132a48"
					arm64 = "b0717912547d5ec7c1cf02ab61543fe1034ac6d1e91a4bba96d317cab5b9fe42"
				}
			}
		},
		@{
			# Source: the .sha256 file published next to each zip (re-hashed from the x64 download)
			Name = "cargo-nextest"
			Kind = "zip"
			VersionSource = "env:NEXTEST_VERSION"
			Url = "https://github.com/nextest-rs/nextest/releases/download/cargo-nextest-{version}/cargo-nextest-{version}-{arch}.zip"
			Arch = @{ x64 = "x86_64-pc-windows-msvc"; arm64 = "aarch64-pc-windows-msvc" }
			StripRoot = $false
			PathDirs = @(".")
			Probe = "cargo-nextest.exe"
			ProbeArgs = @("nextest", "--version")
			Sha256 = @{
				"0.9.154" = @{
					x64 = "5e12f72b603894c6e0a2b2b8c4421e1a3009633ff6ef49be8c85be61f43a9e83"
					arm64 = "bc74b7b67ff0abdb955c5797e104c757975ce4bcaf9c8d4a5f440af5ca0ca8b5"
				}
			}
		},
		@{
			# Source: the .zip.sha256 file published next to each zip (x64 re-hashed from the download)
			Name = "cargo-auditable"
			Kind = "zip"
			VersionSource = "env:AUDITABLE_VERSION"
			Url = "https://github.com/rust-secure-code/cargo-auditable/releases/download/v{version}/cargo-auditable-{arch}.zip"
			Arch = @{ x64 = "x86_64-pc-windows-msvc"; arm64 = "aarch64-pc-windows-msvc" }
			StripRoot = $false
			PathDirs = @(".")
			Probe = "cargo-auditable.exe"
			ProbeArgs = @("auditable", "--version")
			ProbePrintsVersion = $false
			Sha256 = @{
				"0.7.8" = @{
					x64 = "c6c104a0f9d9ca84d907eff894a07ac8d21072fd30b243b989849548da46904f"
					arm64 = "ad556313642a13e4f883b86f137299873f304fbd0bcfe25daee3860c25b3193d"
				}
			}
		},
		@{
			# Source: GitHub release asset digest. Needs about 3 GB extracted.
			Name = "llvm"
			Kind = "tarxz"
			RequiredIf = "aws-lc-rs"
			VersionSource = "psd1"
			Version = "22.1.8"
			Url = "https://github.com/llvm/llvm-project/releases/download/llvmorg-{version}/clang+llvm-{version}-{arch}.tar.xz"
			Arch = @{ x64 = "x86_64-pc-windows-msvc"; arm64 = "aarch64-pc-windows-msvc" }
			StripRoot = $true
			PathDirs = @("bin")
			Probe = "bin\clang-cl.exe"
			ProbeArgs = @("--version")
			Sha256 = @{
				"22.1.8" = @{
					x64 = "d96c2cc1736f4eb7fa43cb9bbdf56d93551a9ae0a9aadb9c99c3c3b2b712a234"
					arm64 = "de718c58ebbc5f61d58c17b90457fcf42983bc2c4a4aba3e010d108713bfd7f1"
				}
			}
		},
		@{
			# Source: cmake-<version>-SHA-256.txt published with the release
			Name = "cmake"
			Kind = "zip"
			RequiredIf = "aws-lc-rs"
			VersionSource = "psd1"
			Version = "4.5.1"
			Url = "https://github.com/Kitware/CMake/releases/download/v{version}/cmake-{version}-windows-{arch}.zip"
			Arch = @{ x64 = "x86_64"; arm64 = "arm64" }
			StripRoot = $true
			PathDirs = @("bin")
			Probe = "bin\cmake.exe"
			ProbeArgs = @("--version")
			Sha256 = @{
				"4.5.1" = @{
					x64 = "bfe6eadb245dc8213e0d3feea316b520cb2aae92f5667ffd76059ba6b05c430c"
					arm64 = "6782f11382941bb85c406eb3bd32a702222d8956535ae9cec5ee77395be2cc78"
				}
			}
		},
		@{
			# Source: nasm.us publishes no checksum file; hashed locally from a download over TLS.
			# There is no native arm64 build, the x64 binary runs under emulation.
			Name = "nasm"
			Kind = "zip"
			RequiredIf = "aws-lc-rs"
			VersionSource = "psd1"
			Version = "3.02"
			Url = "https://www.nasm.us/pub/nasm/releasebuilds/{version}/{arch}/nasm-{version}-{arch}.zip"
			Arch = @{ x64 = "win64"; arm64 = "win64" }
			StripRoot = $true
			PathDirs = @(".")
			Probe = "nasm.exe"
			ProbeArgs = @("--version")
			Sha256 = @{
				"3.02" = @{
					x64 = "161d0bfaff53c2f9e9f3e69fd0672323ebabafd1268976a5cec11be92a19aee7"
					arm64 = "161d0bfaff53c2f9e9f3e69fd0672323ebabafd1268976a5cec11be92a19aee7"
				}
			}
		}
	)
}
