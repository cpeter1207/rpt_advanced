# Speech adapter examples

The speech adapter keeps Sherpa-ONNX running in a separate local process.
Sherpa uses its native API and returns source-rate floating-point samples as
they become available. The controller owns speech caching and joins.

Sherpa uses ONNX voices. An installed Sherpa voice has a filename ending in
`.sherpa.onnx` and a sibling `tokens.txt`. A voice can include a Sherpa
`lexicon.txt`. The adapter also supplies pronunciation for English letters,
digits, and radio terminology. Existing Piper voices with compatible ONNX
models and JSON phoneme maps are converted in memory. Incompatible selections
use the installed Amy Low voice. The Piper executable is unnecessary for
ONNX synthesis.

The `piper` script in this directory retains the existing dispatch name for
non-neural selectors. Its helpers live under `/opt/rpt-advanced-tts`.
Each selector has an adjacent `.json` file that declares its sample rate.

| Model basename | Helper | Runtime | Sample rate |
| --- | --- | --- | ---: |
| picotts-en-US | pico-piper | libttspico.so.0 and en-US Pico resources | 16000 Hz |
| espeak-ng-en-US | espeak-ng-speech | libespeak-ng.so.1 and English voice data | 22050 Hz |
| flite-slt | flite-slt-helper | libflite.so.1 and libflite_cmu_us_slt.so.1 | 16000 Hz |
| rhvoice-en-US | rhvoice-en-US-helper | libRHVoice.so.5 and the Slt voice | 24000 Hz |
| dectalk-en-US | dectalk-piper | Separately licensed DECtalk engine and English dictionary | 11025 Hz |

The DECtalk selector fails quietly unless its dedicated `dectalk/bin/say` is executable. It runs in the engine directory, uses private libraries from `dectalk/lib`, and sends literal text through an anonymous memory file. Normal speed maps to 180 words per minute, with a 75–600 WPM range. The helper treats square brackets as spoken words and replaces characters outside Windows-1252 with a question mark.

Run `sh -n piper` to check the dispatcher. For a dependency-free check of the installed language helpers, run `./pico-piper --help`, `./espeak-ng-speech --help`, `./flite-slt-helper --help`, and `./rhvoice-en-US-helper --help` from this directory. The command below checks PicoTTS through the dispatcher in a test environment.

```sh
printf '%s\n' 'Node five two four nine five one is ready.' |
    /usr/bin/piper --model /opt/rpt-advanced-tts/voices/picotts-en-US \
        --output_raw --length_scale 001.000000 > utterance.s16le
test -s utterance.s16le
```

## Management inventory

The authenticated API root links to the voice catalog through
`rpt:speech-voices`. The catalog lists available Sherpa and compatible legacy ONNX voices and
installed dispatcher selectors with their provider, label, model value and
sample rate. Select a voice through General's existing speech voice setting.
Message parts inherit it unless they have a speech model override.

Installed engines and voices are maintained through their existing package or
installation tools. The management API can upload a compatible Piper-format ONNX model of up to
256 MiB with its companion JSON configuration. It stores chunks of up to
512 KiB in the protected configuration store. The normal speech adapter
renders a short preview off the radio path before the model becomes available
to select. An incomplete or failed upload remains an unready draft. A draft
with all its bytes present can retry validation by submitting an empty chunk
at the current offset. A managed upload can be removed when the controller
has no saved or effective reference to it.
