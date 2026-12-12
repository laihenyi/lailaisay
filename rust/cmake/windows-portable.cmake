# Distribution builds must not inherit the CI runner's SIMD capabilities.
# This whisper.cpp version does not runtime-dispatch these compiler flags.
foreach(feature NATIVE AVX AVX2 AVX512 AVX512_VBMI AVX512_VNNI AVX512_BF16 FMA F16C AMX_TILE AMX_INT8 AMX_BF16)
    set(GGML_${feature} OFF CACHE BOOL "Portable Windows x64 baseline" FORCE)
endforeach()

# cmake-rs 0.1.58 can replace Visual Studio's Release flags with the CRT
# flags alone. Preserve those flags and restore optimization for whisper.cpp
# and ggml. CMAKE_PROJECT_INCLUDE may run more than once in the same tree.
if(MSVC)
    foreach(lang C CXX)
        set(_lailaisay_release "${CMAKE_${lang}_FLAGS_RELEASE}")
        foreach(flag /O2 /Ob2 /DNDEBUG)
            if(NOT " ${_lailaisay_release} " MATCHES " ${flag} ")
                string(APPEND _lailaisay_release " ${flag}")
            endif()
        endforeach()
        set(CMAKE_${lang}_FLAGS_RELEASE "${_lailaisay_release}" CACHE STRING "MSVC Release flags" FORCE)
    endforeach()
    unset(_lailaisay_release)
endif()
