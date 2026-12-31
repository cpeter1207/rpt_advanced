/* SPDX-License-Identifier: GPL-2.0-or-later */
/** @file Run the installed ABI against both discovery and subscription calls. */
#include <rptadvstatus/rptadvstatus.h>
#include <string.h>

/** Check the complete v1 table before using its function pointers. */
static int compatible(const struct rptadv_status_api_v1 *api)
{
    return api && api->struct_size >= sizeof(*api) &&
           api->abi_version == RPTADV_STATUS_ABI && api->render && api->release;
}

/** The document is length-delimited and may not have a trailing NUL. */
static int contains(const struct rptadv_status_document_v1 *doc, const char *needle)
{
    const size_t n = strlen(needle);
    for (size_t i = 0; i + n <= doc->len; ++i) {
        if (!memcmp(doc->data + i, needle, n)) {
            return 1;
        }
    }
    return 0;
}

/** Return nonzero on any installed contract or lifetime mismatch. */
int main(void)
{
    const struct rptadv_status_api_v1 *api = rptadv_status_descriptor_v1();
    if (!compatible(api)) {
        return 1;
    }
    struct rptadv_status_api_v1 wrong = *api;
    ++wrong.abi_version;
    if (compatible(&wrong)) {
        return 2;
    }
    struct rptadv_status_document_v1 profile = {0}, query = {0};
    const uint8_t input[] = "topics=meters,links&meter_hz=5";
    if (api->render(RPTADV_STATUS_STREAM_PROFILE, NULL, 0, &profile)) {
        return 3;
    }
    int valid = api->render(RPTADV_STATUS_STREAM, input, sizeof(input) - 1, &query) == 0 &&
                contains(&query, "\"meter_hz\":5") && contains(&query, "links%2Cmeters") &&
                contains(&profile, "\"rptadv.status.v1\"");
    api->release(query.owner);
    api->release(profile.owner);
    struct rptadv_status_document_v1 invalid = {0};
    return !valid || !api->render(RPTADV_STATUS_SNAPSHOT, input, sizeof(input) - 1, &invalid) ||
           invalid.owner || invalid.data || invalid.len;
}
