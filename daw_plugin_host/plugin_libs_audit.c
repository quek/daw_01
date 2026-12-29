/*
 * プラグインが探すライブラリの置き場 (LIBS_DIR) を、「どこにも無かったときに最後に見る場所」として足す ld.so の audit (rtld-audit(7))。
 *
 * ld.so は RPATH → LD_LIBRARY_PATH → RUNPATH → 既定の場所の順に探す。既定の場所 (glibc の lib) に無ければ、置き場の同じ名前へ
 * 読み替える。普通の Linux の /usr/lib と同じ位置なので、プラグインが RPATH / RUNPATH で同梱しているものは今までどおり勝つ
 * (LD_LIBRARY_PATH で渡すと RUNPATH に、先に読んでおくと両方に勝ってしまう。2026-12-29 に小さな見本で確認)。
 *
 * audit は専用の namespace に読まれる。libc をリンクすると 2 つ目の libc が入るので、使わずに書く。la_symbind や la_pltenter を
 * 持たないので、関数の呼び出しは遅くならない。la_objsearch は ld.so の lock の中で呼ばれるので、buffer は 1 つでよい。
 *
 * flake.nix の pluginLibs がビルドする。使う側は src/plugin_env.rs。このファイルだけを変えても direnv は dev shell を作り直さない
 * (見張るのは flake.nix) ので、`direnv reload` を打つ。
 */
#define _GNU_SOURCE
#include <link.h>
#include <sys/syscall.h>

#ifndef __x86_64__
#error "x86_64 only"
#endif

static int exists(const char *path)
{
    long ret;
    __asm__ volatile("syscall" : "=a"(ret) : "a"((long)SYS_access), "D"(path), "S"(0L) : "rcx", "r11", "memory");
    return ret == 0;
}

unsigned int la_version(unsigned int version)
{
    return version < LAV_CURRENT ? version : LAV_CURRENT;
}

char *la_objsearch(const char *name, uintptr_t *cookie, unsigned int flag)
{
    static char path[4096] = LIBS_DIR "/";
    (void)cookie;
    if (flag != LA_SER_DEFAULT || exists(name))
        return (char *)name;
    const char *file = name;
    for (const char *p = name; *p; p++)
        if (*p == '/')
            file = p + 1;
    char *out = path + sizeof(LIBS_DIR "/") - 1;
    while (*file) {
        if (out == path + sizeof(path) - 1)
            return (char *)name;
        *out++ = *file++;
    }
    *out = 0;
    return path;
}
