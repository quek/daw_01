// 困った振る舞いをする小さな CLAP。振る舞いは -D で選ぶ (無ければ普通の、音を出さない effect)。
//
//   CALLS_AGAIN  on_main_thread() の中で、また request_callback() を頼み続ける。
//   STUCK        process() がロックを握ったまま戻らない。タイマー・on_main_thread()・設定の保存は同じロックを取る。
//   HANGS_TIMER  タイマーの 10 回目 (1 秒後) から戻らない。
//   HANGS_SAVE   設定の保存の 2 回目から戻らない。
//   MARKS_TWICE  再生中に、同じ位置で 2 回続けて process() が呼ばれたら、ファイル <id>.twice を作る (場所は環境変数 ODD_CLAP_DIR)。
//   ABORTS       読み込むと落ちる。
//   SLEEPS       読み込むと、孫プロセスを残して戻ってこない。
//
// ID = plugin id。ヘッダー (clap 1.2) の形をそのまま書き写してある。
#include <pthread.h>
#include <stdbool.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <unistd.h>

typedef struct { uint32_t major, minor, revision; } version_t;
typedef struct host {
    version_t version; void *data; const char *name, *vendor, *url, *host_version;
    const void *(*get_extension)(const struct host *, const char *);
    void (*request_restart)(const struct host *), (*request_process)(const struct host *), (*request_callback)(const struct host *);
} host_t;
typedef struct { bool (*add)(const host_t *, uint32_t, uint32_t *), (*remove)(const host_t *, uint32_t); } host_timer_t;
typedef struct { version_t version; const char *id, *name, *vendor, *url, *manual, *support, *plugin_version, *description; const char *const *features; } desc_t;
typedef struct { const desc_t *desc; void *data; void *calls[10]; } plugin_t;
typedef struct { uint32_t size, time; uint16_t space, type; uint32_t event_flags, flags; int64_t beats; } transport_t;
typedef struct { int64_t steady_time; uint32_t frames; const transport_t *transport; } process_t;
typedef struct ostream { void *ctx; int64_t (*write)(const struct ostream *, const void *, uint64_t); } ostream_t;
typedef struct istream { void *ctx; int64_t (*read)(const struct istream *, void *, uint64_t); } istream_t;

static const char *const features[] = {"audio-effect", 0};
static const desc_t desc = {{1, 2, 0}, ID, ID, "", "", "", "", "1", "", features};
static const host_t *host;
static pthread_mutex_t lock = PTHREAD_MUTEX_INITIALIZER;

static void take_lock(void) {
    pthread_mutex_lock(&lock);
    pthread_mutex_unlock(&lock);
}

static bool init(const plugin_t *p) {
#if defined(STUCK) || defined(HANGS_TIMER)
    uint32_t id;
    const host_timer_t *timer = host->get_extension(host, "clap.timer-support");
    if (!timer || !timer->add(host, 100, &id)) return false;
#endif
#ifdef CALLS_AGAIN
    host->request_callback(host);
#endif
    return true;
}
static void nothing(const plugin_t *p) {}
static bool yes(const plugin_t *p) { return true; }
static bool activate(const plugin_t *p, double rate, uint32_t min, uint32_t max) { return true; }
static int32_t process(const plugin_t *p, const process_t *process) {
#ifdef MARKS_TWICE
    static int64_t last = -1;
    const transport_t *t = process->transport;
    int64_t now = t && (t->flags & 1 << 4) ? t->beats : -1;
    char path[4096];
    snprintf(path, sizeof path, "%s/%s.%s", getenv("ODD_CLAP_DIR"), ID, now >= 0 && now == last ? "twice" : "played");
    if (now >= 0) fclose(fopen(path, "w"));
    last = now;
#endif
#ifdef STUCK
    pthread_mutex_lock(&lock);
    host->request_callback(host);
    for (;;) pause();
#endif
    return 1;
}
static void on_main_thread(const plugin_t *p) {
    take_lock();
#ifdef CALLS_AGAIN
    host->request_callback(host);
#endif
}
static void on_timer(const plugin_t *p, uint32_t id) {
    take_lock();
#ifdef HANGS_TIMER
    static int times;
    if (++times >= 10) for (;;) pause();
#endif
}

// 設定 = id と、保存した回数 (1 桁)。
static bool save(const plugin_t *p, const ostream_t *s) {
    static char times = '0';
    take_lock();
    times++;
#ifdef HANGS_SAVE
    if (times >= '2') for (;;) pause();
#endif
    return s->write(s, ID, strlen(ID)) == (int64_t)strlen(ID) && s->write(s, &times, 1) == 1;
}
static bool load(const plugin_t *p, const istream_t *s) {
    char byte;
    while (s->read(s, &byte, 1) > 0) {}
    return true;
}
static const struct { void *on_timer; } timer = {on_timer};
static const struct { void *save, *load; } state = {save, load};
static const void *get_extension(const plugin_t *p, const char *id) {
    if (!strcmp(id, "clap.timer-support")) return &timer;
    if (!strcmp(id, "clap.state")) return &state;
    return 0;
}

static const plugin_t plugin = {
    &desc, 0, {init, nothing, activate, nothing, yes, nothing, nothing, process, get_extension, on_main_thread},
};
static uint32_t count(const void *f) { return 1; }
static const desc_t *get(const void *f, uint32_t i) { return &desc; }
// 1 つのプロセスに 1 つだけ作られる前提。
static const plugin_t *create(const void *f, const host_t *h, const char *id) { host = h; return &plugin; }
static const struct { void *count, *get, *create; } factory = {count, get, create};
static bool entry_init(const char *path) {
#ifdef ABORTS
    abort();
#endif
#ifdef SLEEPS
    if (system("sleep 60 &")) {}
    for (;;) pause();
#endif
    return true;
}
static void entry_deinit(void) {}
static const void *get_factory(const char *id) { return strcmp(id, "clap.plugin-factory") ? 0 : &factory; }
__attribute__((visibility("default"))) const struct { version_t v; void *init, *deinit, *get_factory; } clap_entry = {{1, 2, 0}, entry_init, entry_deinit, get_factory};
