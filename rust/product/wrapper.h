/* SPDX-License-Identifier: GPL-2.0-or-later */
#include "include/rptadv_product.h"
#include "../control-asterisk-adapter/include/rptadv_control_asterisk_adapter.h"
#include "../file-adapter/include/rptadv_file_adapter.h"
#include "../speech-adapter/include/rptadv_speech_adapter.h"
#include "../gpiod-adapter/include/rptadv_gpiod_adapter.h"
#include "../hwmon-adapter/include/rptadv_hwmon_adapter.h"
#include <rate_adjusting_pcm_ring3/rate_adjusting_pcm_ring3.h>
#include <rptadv_samplerate_adapter/rptadv_samplerate_adapter.h>
#include <rptadvstatus/rptadvstatus.h>
#include <rptadvcontrollerapi/rptadvcontrollerapi.h>
#include <rptadvradio/rptadvradio.h>
#include <rptadv_gpio_adapter/rptadv_gpio_adapter.h>
#include <rptadv_portaudio_alsa_adapter/rptadv_portaudio_alsa_adapter.h>
#include <rptadv_ffmpeg_adapter/rptadv_ffmpeg_adapter.h>
#include <usbradioplus_product.h>
