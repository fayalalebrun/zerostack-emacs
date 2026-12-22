{ mkShell
, zerostack-toolchain
, zerostack-musl-target
, lib
, pkgsStatic
, stdenv
, zerostack
}:

let
  target = zerostack-musl-target;
  suffix = builtins.replaceStrings [ "-" ] [ "_" ] target;
  cc = pkgsStatic.stdenv.cc;
  prefix = "${cc}/bin/${cc.targetPrefix}";
in
mkShell ({
  inputsFrom = [ zerostack ];
  LD_LIBRARY_PATH = lib.makeLibraryPath [ stdenv.cc.cc.lib ];
  buildInputs = [ zerostack-toolchain ];
} // lib.optionalAttrs (target != null) {
  # Keep build scripts and proc macros native. Only the target needs musl.
  CARGO_BUILD_TARGET = target;
  "CARGO_TARGET_${lib.toUpper suffix}_LINKER" = "${prefix}cc";
  # The static libstdc++ used by esaxx-rs is not position independent.
  "CARGO_TARGET_${lib.toUpper suffix}_RUSTFLAGS" = "-C relocation-model=static";
  "CC_${suffix}" = "${prefix}cc";
  "CXX_${suffix}" = "${prefix}c++";
  "AR_${suffix}" = "${prefix}ar";
})
