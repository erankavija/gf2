#ifndef GF2_M4RIE_MAP_H
#define GF2_M4RIE_MAP_H

#include <m4rie/m4rie.h>

static inline void free_m4rie_map(blm_t *map) {
    if (map && map->f) {
        blm_free(map);
    } else if (map) {
        /* The pinned destructor dereferences absent DJB maps. */
        mzd_free(map->F);
        mzd_free(map->G);
        mzd_free(map->H);
        m4ri_mm_free(map);
    }
}

#endif
