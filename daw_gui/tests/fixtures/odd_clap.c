// 困った振る舞いをする小さな CLAP。振る舞いは -D で選ぶ (無ければ普通の、音を出さない effect)。
//
//   CALLS_AGAIN  on_main_thread() の中で、また request_callback() を頼み続ける。
//   STUCK        process() がロックを握ったまま戻らない。タイマー・on_main_thread()・設定の保存は同じロックを取る。
//   HANGS_TIMER  タイマーの 10 回目 (1 秒後) から戻らない。
//   HANGS_SAVE   設定の保存の 2 回目から戻らない。
//   MARKS_TWICE  再生中に、同じ位置で 2 回続けて process() が呼ばれたら、ファイル <id>.twice を作る (場所は環境変数 ODD_CLAP_DIR)。
//   ABORTS       読み込むと落ちる。
//   SLEEPS       読み込むと、孫プロセスを残して戻ってこない。
//   PRESETS      プリセットを 2 つ (warm / cold) 持つ。設定は、読み込んだプリセットの名前だけ。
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
#ifdef PRESETS
static char loaded[16] = "init";
static bool save_preset(const plugin_t *p, const ostream_t *s) { return s->write(s, loaded, strlen(loaded)) == (int64_t)strlen(loaded); }
static bool restore_preset(const plugin_t *p, const istream_t *s) {
    memset(loaded, 0, sizeof loaded);
    return s->read(s, loaded, sizeof loaded - 1) > 0;
}
static bool from_location(const plugin_t *p, uint32_t kind, const char *location, const char *key) {
    if (kind != 1 || location) return false;
    strcpy(loaded, key);
    return true;
}
static const struct { void *save, *load; } preset_state = {save_preset, restore_preset};
static const struct { void *from_location; } preset_load = {from_location};

typedef struct receiver {
    void *data;
    void (*on_error)(const struct receiver *, int32_t, const char *);
    bool (*begin)(const struct receiver *, const char *name, const char *key);
    void (*plugin_id)(const struct receiver *, const char *const id[2]);
} receiver_t;
typedef struct indexer {
    version_t version; const char *info[4]; void *data;
    void *filetype;
    bool (*location)(const struct indexer *, const void *);
} indexer_t;
static const indexer_t *indexer;
static const struct { version_t v; const char *id, *name, *vendor; } provider_desc = {{1, 2, 0}, "presets", "presets", ""};
static bool provider_init(const void *p) {
    static const struct { uint32_t flags; const char *name; uint32_t kind; const char *location; } inside = {1, "Factory", 1, 0};
    return indexer->location(indexer, &inside);
}
static void provider_destroy(const void *p) {}
static bool metadata(const void *p, uint32_t kind, const char *location, const receiver_t *r) {
    static const char *const names[][2] = {{"Warm Pad", "warm"}, {"Cold Pad", "cold"}}, *const id[2] = {"clap", ID};
    for (int i = 0; i < 2; i++)
        if (r->begin(r, names[i][0], names[i][1])) r->plugin_id(r, id);
    return true;
}
static const struct { const void *desc; void *data, *init, *destroy, *metadata, *extension; } provider =
    {&provider_desc, 0, provider_init, provider_destroy, metadata, 0};
static uint32_t providers(const void *f) { return 1; }
static const void *provider_at(const void *f, uint32_t i) { return &provider_desc; }
static const void *provider_create(const void *f, const indexer_t *i, const char *id) { indexer = i; return &provider; }
static const struct { void *count, *get, *create; } presets = {providers, provider_at, provider_create};
#endif

static const struct { void *on_timer; } timer = {on_timer};
static const struct { void *save, *load; } state = {save, load};
static const void *get_extension(const plugin_t *p, const char *id) {
    if (!strcmp(id, "clap.timer-support")) return &timer;
#ifdef PRESETS
    if (!strcmp(id, "clap.state")) return &preset_state;
    if (!strcmp(id, "clap.preset-load/2")) return &preset_load;
#endif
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
static const void *get_factory(const char *id) {
#ifdef PRESETS
    if (!strcmp(id, "clap.preset-discovery-factory/2")) return &presets;
#endif
    return strcmp(id, "clap.plugin-factory") ? 0 : &factory;
}
__attribute__((visibility("default"))) const struct { version_t v; void *init, *deinit, *get_factory; } clap_entry = {{1, 2, 0}, entry_init, entry_deinit, get_factory};
