#ifndef _ARA_SHIM_STDINT_H
#define _ARA_SHIM_STDINT_H
/* Minimal stdint.h shim (x86_64 Linux / LP64 widths) for ARAInterface.h. */
typedef signed char        int8_t;
typedef unsigned char      uint8_t;
typedef short              int16_t;
typedef unsigned short     uint16_t;
typedef int                int32_t;
typedef unsigned int       uint32_t;
typedef long               int64_t;
typedef unsigned long      uint64_t;
typedef long               intptr_t;
typedef unsigned long      uintptr_t;
#endif
