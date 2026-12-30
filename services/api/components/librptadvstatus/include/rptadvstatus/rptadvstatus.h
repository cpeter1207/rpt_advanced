/* SPDX-License-Identifier: GPL-2.0-or-later */
/** @file
 * Version 1 of the controller status query and discovery contract.
 * These operations allocate and belong outside media callbacks.
 */
#ifndef RPTADV_STATUS_H
#define RPTADV_STATUS_H

#include <stddef.h>
#include <stdint.h>

#ifdef __cplusplus
extern "C" {
#endif

/** The consumer must check this against the descriptor before calling it. */
#define RPTADV_STATUS_ABI 1u

/** A query omits the leading question mark. A profile takes no input. */
enum rptadv_status_operation {
    RPTADV_STATUS_SNAPSHOT = 0, /**< Parse a paged snapshot selector. */
    RPTADV_STATUS_STREAM = 1, /**< Parse a live subscription selector. */
    RPTADV_STATUS_SNAPSHOT_PROFILE = 2, /**< Snapshot discovery document. */
    RPTADV_STATUS_STREAM_PROFILE = 3 /**< WebSocket discovery document. */
};

/** One immutable UTF-8 JSON value. The library owns all returned memory. */
struct rptadv_status_document_v1 {
    void *owner; /**< Opaque allocation handle. */
    const uint8_t *data; /**< Borrowed bytes, valid until release. */
    size_t len; /**< Exact number of bytes. No terminator is appended. */
};

/** Check the size and major version and retain the library until all handles close. */
struct rptadv_status_api_v1 {
    uint32_t struct_size; /**< Byte size of this table. */
    uint32_t abi_version; /**< Major interface number. */
    /**
     * Supply up to 16384 input bytes and an aligned, empty output slot.
     * Input may be NULL only when the size is zero. The output and input must
     * not overlap. Returns zero on success or -1 for invalid requests.
     * Malformed input produces no document. The caller retains its input.
     */
    int32_t (*render)(uint32_t operation, const uint8_t *input, size_t length,
                      struct rptadv_status_document_v1 *output);
    /** Release a successful handle exactly once. A NULL handle is allowed. */
    void (*release)(void *owner);
};

/** Return the immutable descriptor. This pointer is valid until unload. */
const struct rptadv_status_api_v1 *rptadv_status_descriptor_v1(void);

#ifdef __cplusplus
}
#endif
#endif
