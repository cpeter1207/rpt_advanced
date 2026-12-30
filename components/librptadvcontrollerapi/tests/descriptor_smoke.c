/* SPDX-License-Identifier: GPL-2.0-or-later */
/** @file Run public and private staging against the installed library. */
#include <rptadvcontrollerapi/rptadvcontrollerapi.h>
#include <string.h>

/** Require separated outputs and an indexed refusal of indirect reads. */
int main(void)
{
    const struct rptadv_controller_api_v1 *api = rptadv_controller_api_descriptor_v1();
    if (!api || api->struct_size < sizeof(*api) || api->abi_version != RPTADV_CONTROLLER_API_ABI ||
        !api->stage || !api->release || !api->describe) {
        return 1;
    }
    const uint8_t options[] =
        "{\"mount\":\"/api/v1\",\"webrtc\":false,\"preview\":false,\"access\":false,"
        "\"voice\":false,\"commissioning\":false,\"stream_profile\":{}}";
    struct rptadv_stage_v1 document = {0};
    if (api->describe(options, sizeof(options) - 1, &document)) {
        return 3;
    }
    int rendered = document.owner && document.data && document.len && !document.edit_count &&
                   document.data[0] == '{' && document.data[document.len - 1] == '}';
    api->release(document.owner);
    if (!rendered) {
        return 4;
    }
    const uint8_t context[] =
        "{\"mode\":\"patch\",\"prior\":{\"configuration\":{}},"
        "\"writable\":[\"/configuration\"],\"server_owned\":[],"
        "\"secret_slots\":[\"/configuration/password\"]}";
    const uint8_t body[] =
        "[{\"op\":\"add\",\"path\":\"/configuration/password\",\"value\":\"synthetic\"}]";
    const uint8_t forbidden[] =
        "[{\"op\":\"copy\",\"from\":\"/configuration/password\",\"path\":\"/configuration/a\"}]";
    const char public_json[] = "{\"configuration\":{}}";
    const char value[] = "\"synthetic\"";
    struct rptadv_stage_v1 result = {0};
    if (api->stage(context, sizeof(context) - 1, body, sizeof(body) - 1, &result)) {
        return 2;
    }
    int valid = result.owner && result.data && result.len == sizeof(public_json) - 1 &&
                !memcmp(result.data, public_json, result.len) && result.operation == SIZE_MAX &&
                result.edit_count == 1 && result.edits && result.edits[0].slot == 0 &&
                result.edits[0].len == sizeof(value) - 1 && result.edits[0].data &&
                !memcmp(result.edits[0].data, value, sizeof(value) - 1);
    api->release(result.owner);
    struct rptadv_stage_v1 denied = {0};
    return !valid ||
           api->stage(context, sizeof(context) - 1, forbidden, sizeof(forbidden) - 1, &denied) != 4 ||
           denied.owner || denied.edits || denied.data || denied.operation != 0;
}
