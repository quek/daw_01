#ifndef _ARA_SHIM_STDDEF_H
#define _ARA_SHIM_STDDEF_H
/* Minimal freestanding stddef.h shim for parsing ARAInterface.h with a
   resource-header-less libclang. Widths are those of x86_64 Linux (LP64). */
typedef unsigned long size_t;
typedef long          ptrdiff_t;
typedef int           wchar_t;
#ifndef NULL
#define NULL ((void *)0)
#endif
#define offsetof(t, m) __builtin_offsetof(t, m)
#endif
