# CMake toolchain for Windows builds, set by scripts/msvc-env.ps1 (CMAKE_TOOLCHAIN_FILE, with
# CMAKE_GENERATOR=Ninja). Only chiavdf, the ARCADE chain's proof of time, builds with CMake.
#
# chiavdf's library proves with ProveSlow (C++ over MPIR on Windows, GMP elsewhere). Built by
# clang-cl it ran about 13% faster than built by cl.exe on GitHub's Windows runners (153,000 vs
# 135,000 steps a second, 2026-12-03). A proof is the same bytes either way (arcade-arc's
# a_proof_of_time_is_the_same_on_every_platform pins one).
#
# Everything else (libmdbx, secp256k1, Bitcoin Core's consensus code) is built by the cc crate
# and keeps cl.exe.
#
# The environment points every CMake build at this file, so it switches compilers for chiavdf's
# source only. Any other CMake build keeps cl.exe (still through Ninja, with the MSVC tools on the
# PATH from msvc-env.ps1): RandomX (randomx-rs, ARCADE work stamps) uses SSSE3 and AES intrinsics
# in files built without those target features, which cl.exe accepts and clang-cl refuses
# (2026-12-04: main's Windows CI stopped in randomx-rs's build after #445 and #451 met).
if(NOT CMAKE_SOURCE_DIR MATCHES "chiavdf")
  # cl.exe, with the release C runtime in a Debug build too (msvc-rules.cmake).
  set(CMAKE_USER_MAKE_RULES_OVERRIDE "${CMAKE_CURRENT_LIST_DIR}/msvc-rules.cmake")
  return()
endif()
set(_clang_cl "$ENV{ARCADE_CLANG_CL}")
if(NOT _clang_cl)
  set(_clang_cl clang-cl)
endif()
set(CMAKE_C_COMPILER "${_clang_cl}")
set(CMAKE_CXX_COMPILER "${_clang_cl}")
set(CMAKE_USER_MAKE_RULES_OVERRIDE "${CMAKE_CURRENT_LIST_DIR}/clang-cl-rules.cmake")
# The runner's newest MSVC STL may ask for a newer Clang than the LLVM installed (STL1000).
set(CMAKE_CXX_FLAGS "${CMAKE_CXX_FLAGS} /D_ALLOW_COMPILER_AND_STL_VERSION_MISMATCH")
