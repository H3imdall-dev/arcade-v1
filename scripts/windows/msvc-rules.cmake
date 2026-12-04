# Read after CMake's Windows platform files (CMAKE_USER_MAKE_RULES_OVERRIDE, set in clang-cl.cmake)
# for a CMake build other than chiavdf's, which keeps cl.exe. Through Ninja, a Debug build gets
# CMake's /MDd (the debug C runtime); Rust links the release one (/MD, which the cmake crate also
# passes), and randomx-rs's DLL failed to link (_CrtDbgReport, _calloc_dbg unresolved).
foreach(lang C CXX)
  string(REPLACE "/MDd" "/MD" CMAKE_${lang}_FLAGS_DEBUG_INIT "${CMAKE_${lang}_FLAGS_DEBUG_INIT}")
endforeach()
