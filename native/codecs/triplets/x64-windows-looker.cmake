# Looker's codec DLLs: dynamic libraries (LGPL libheif/libde265 must stay replaceable) with the C runtime linked
# in (a Store install can't count on the Visual C++ redistributable), release only.
set(VCPKG_TARGET_ARCHITECTURE x64)
set(VCPKG_CRT_LINKAGE static)
set(VCPKG_LIBRARY_LINKAGE dynamic)
set(VCPKG_BUILD_TYPE release)

# No build paths in the DLLs (they hold the Windows user name): __FILE__ (FFmpeg's and mpg123's messages) loses
# everything up to the folder vcpkg and its install root sit in, and each DLL names its PDB by file name only.
# VCPKG_ROOT_DIR is vcpkg's own variable, set when a port builds (this file names no folder itself).
if(DEFINED VCPKG_ROOT_DIR)
    get_filename_component(z_looker_build_root "${VCPKG_ROOT_DIR}" DIRECTORY)
    set(VCPKG_C_FLAGS "/d1trimfile:${z_looker_build_root}/")
    set(VCPKG_CXX_FLAGS "/d1trimfile:${z_looker_build_root}/")
endif()
set(VCPKG_LINKER_FLAGS "/PDBALTPATH:%_PDB%")
