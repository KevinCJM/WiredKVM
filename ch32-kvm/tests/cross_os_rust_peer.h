#include <stdbool.h>
void *wk_interop_new(bool host);
void wk_interop_close(void *peer);
char *wk_interop_step(void *peer, const char *json);
void wk_interop_free(char *json);
