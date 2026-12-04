# Read after CMake's Windows platform files (CMAKE_USER_MAKE_RULES_OVERRIDE, set in clang-cl.cmake).
# chiavdf names its static library and its DLL both chiavdfc; with the DLL's import library also
# called chiavdfc.lib, Ninja refuses the build ("multiple rules generate chiavdfc.lib"). The
# import library becomes chiavdfc.dll.lib; the static one, which the Rust crate links, keeps its name.
set(CMAKE_IMPORT_LIBRARY_SUFFIX ".dll.lib")
