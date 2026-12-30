/* SPDX-License-Identifier: GPL-2.0-or-later */
/** @file
 * @brief Bounded authoring stage. Context and request are length-delimited UTF-8 JSON.
 */
#ifndef RPTADV_CONTROLLER_API_H
#define RPTADV_CONTROLLER_API_H
#include <stddef.h>
#include <stdint.h>

#ifdef __cplusplus
extern "C" {
#endif

/** Required major ABI. */
#define RPTADV_CONTROLLER_API_ABI 1u

/** One explicit change to a write-only slot. */
struct rptadv_edit_v1 {
    size_t slot;          /**< Zero-based index in the trusted secret_slots policy. */
    const uint8_t *data;  /**< Borrowed token. NULL means explicit removal. */
    size_t len;           /**< Token length, zero on removal. */
};

/** Public and private outputs have separate byte ranges and one owner. */
struct rptadv_stage_v1 {
    void *owner;                        /**< Opaque allocation for release. */
    const uint8_t *data;                /**< Borrowed public authoring JSON. */
    size_t len;                         /**< Authoring byte count. */
    const struct rptadv_edit_v1 *edits; /**< Borrowed in ascending policy order. */
    size_t edit_count;                  /**< Number of explicit edits. */
    size_t operation;                   /**< Failed operation or SIZE_MAX. */
};

/** Compare the version and size before calling any function. */
struct rptadv_controller_api_v1 {
    size_t struct_size;   /**< Size of the exported descriptor. */
    uint32_t abi_version; /**< RPTADV_CONTROLLER_API_ABI. */
    /**
     * Stage a change without committing it. Supply separate, non-null readable
     * context (at most 2 MiB) and request (at most 1 MiB) buffers and an empty
     * non-overlapping result. The context is trusted and comes from the
     * authenticated route owner. The caller wipes the request after use.
     * Returns 0 on success, -1 for invalid ABI arguments or context, or
     * 1 through 6 for syntax, limit, authoring, forbidden, path or failed test.
     */
    int32_t (*stage)(const uint8_t *context, size_t context_len, const uint8_t *body,
                     size_t body_len, struct rptadv_stage_v1 *out);
    /** Release a successful output once, wiping its private values. NULL is allowed. */
    void (*release)(void *owner);
    /**
     * Optional v1 tail added in alpha2. Verify struct_size before reading.
     * Render a public OpenAPI document using a trusted mount, owner flags and
     * status profile in at most 1 MiB of JSON. Never pass client input here.
     * Supply an exclusive non-overlapping result slot. Returns -1 on invalid
     * arguments or 0 with public bytes and no edits. Use release exactly once.
     */
    int32_t (*describe)(const uint8_t *context, size_t len, struct rptadv_stage_v1 *out);
};

/** Immutable v1 table, valid for the lifetime of this loaded library. */
const struct rptadv_controller_api_v1 *rptadv_controller_api_descriptor_v1(void);

#ifdef __cplusplus
}
#endif
#endif
