/* SPDX-License-Identifier: GPL-2.0-or-later */
/** @file Test-only typed station binding for the real Asterisk channel fixture. */
#include <rptadvradio/rptadvradio.h>
#include <stdlib.h>
#include <string.h>
#include <usbradioplus_product.h>

struct plan {
    const char *address;
};

/* Real typed CM119 device selectors address deterministic channels in radio_fixture.c. */
static int select_address(void *context, const UrpNativeStationConfig *config) {
    static const char *const names[] = {"full",         "half",         "media",
                                        "network-a",    "network-b",    "network-dtmf",
                                        "network-echo", "network-full", "network-replacement"};
    if (!config || config->struct_size < sizeof(*config) || config->device_identifier_length != 3 ||
        !config->device_identifier) {
        return -1;
    }
    const uint8_t *name = config->device_identifier;
    if (name[0] != '3' || name[1] != '-' || name[2] < '1' || name[2] > '9') {
        return -1;
    }
    ((struct plan *)context)->address = names[name[2] - '1'];
    return 0;
}

static int prepare(const UrpBoundStationRequest *request, void **out) {
    if (!out) {
        return -1;
    }
    *out = NULL;
    if (!request || request->struct_size != sizeof(*request) || request->abi_version != 1 ||
        !request->candidate_identity || !request->prepared ||
        request->product != usbradioplus_product_descriptor_v1()) {
        return -1;
    }
    const UrpStationOwnershipDescriptor *owner = usbradioplus_station_ownership_descriptor();
    if (!owner || owner->struct_size < sizeof(*owner) || owner->abi_version != 1 ||
        !owner->copy_prepared) {
        return -1;
    }
    void *configuration = NULL;
    if (owner->copy_prepared(request->product, request->prepared, &configuration) != 0) {
        return -1;
    }
    struct plan *plan = calloc(1, sizeof(*plan));
    int code =
        plan ? request->product->native_configuration_visit(configuration, select_address, plan)
             : -1;
    request->product->native_configuration_destroy(configuration);
    if (code || !plan || !plan->address) {
        free(plan);
        return -1;
    }
    *out = plan;
    return 0;
}

static int with_request(const void *raw, void *context, UrpStationRequestChannel request) {
    const struct plan *plan = raw;
    return (plan && request) ? request(context, plan->address) : -1;
}

/* The fixture has no live reconfiguration. A new channel must be acquired and observed. */
static int stage(void *channel, const void *raw) { return channel && raw ? 1 : -1; }
static int finish(void *channel, uint32_t commit) {
    (void)channel;
    (void)commit;
    return -1;
}

/** Prepare an owned SDK candidate without opening or reserving any channel. */
int rptadv_asterisk_station_fixture_prepare(const uint8_t *device, uint32_t device_length,
                                            const UrpAstDescriptor **product, void **output) {
    if (!product || !output) {
        return -1;
    }
    *product = usbradioplus_product_descriptor_v1();
    *output = NULL;
    const struct rptadv_radio_session_config radio = {
        .struct_size = sizeof(radio),
        .abi_version = RPTADV_RADIO_ABI_VERSION,
        .generation_id = 1,
        .native_sample_rate_hz = 48000,
        .interleaved_channels = 2,
        .maximum_receive_frame_count = 960,
        .maximum_transmit_frame_count = 960,
        .publication_interval_ms = 50,
        .receive_input_gain = 1.0f,
        .receive =
            {
                .ctcss_decoder_gain = 1.0f,
                .vox_threshold = 1000,
                .vox_hang_ms = 500,
                .vad_external_delay = 1,
            },
        .qualification = {.advanced_transport = 1, .radio_duplex = 1, .carrier_source = 4},
        .transmit =
            {
                .output_a_route = 1,
                .output_a_tone_gain = 1.0f,
                .output_b_tone_gain = 1.0f,
            },
    };
    const UrpNativeStationConfig station = {
        .struct_size = sizeof(station),
        .abi_version = URP_NATIVE_CONFIG_ABI_VERSION,
        .radio = &radio,
        .device_identifier = device,
        .device_identifier_length = device_length,
        .input_device_channels = 2,
        .output_device_channels = 2,
        .receive_output_gain_db = -6,
        .transmit_preemphasis_corner_hz = 300.0,
        .receive_deemphasis_corner_hz = 300.0,
    };
    static const uint8_t settings[] =
        "{\"physical\":{\"ordinary\":{\"audio_source\":\"cm119\",\"ptt_source\":\"usb\"},"
        "\"parallel_carrier_inverted\":false,\"parallel_ctcss_inverted\":false}}";
    const UrpTypedPreparation args = {
        .struct_size = sizeof(args),
        .abi_version = 1,
        .station = &station,
        .settings = settings,
        .settings_length = sizeof(settings) - 1,
    };
    const UrpPreparationDescriptor *physical = usbradioplus_physical_preparation_descriptor();
    return physical->prepare(&args, NULL, NULL, output);
}

const UrpAstStationBindingDescriptor *usbradioplus_asterisk_station_binding_descriptor(void) {
    static const UrpAstStationBindingDescriptor ops = {.struct_size = sizeof(ops),
                                                       .abi_version = 1,
                                                       .capability_name =
                                                           "usbradioplus.asterisk-station1",
                                                       .prepare = prepare,
                                                       .with_request = with_request,
                                                       .stage = stage,
                                                       .finish = finish,
                                                       .release = free};
    return &ops;
}
