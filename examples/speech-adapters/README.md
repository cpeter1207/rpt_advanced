# Speech adapter examples

The controller invokes `/usr/bin/piper --model PATH --output_raw --length_scale SCALE`, sends UTF-8 on stdin and reads mono signed 16-bit little-endian PCM from stdout. `piper` in this directory is the dispatcher. Its helper executables and `voices/` correspond to paths under `/opt/rpt-advanced-tts`. Each model selector has an adjacent `.json` file that declares its sample rate.

| Model basename | Helper | Runtime | Sample rate |
| --- | --- | --- | ---: |
| picotts-en-US | pico-piper | libttspico.so.0 and en-US Pico resources | 16000 Hz |
| espeak-ng-en-US | espeak-ng-speech | libespeak-ng.so.1 and English voice data | 22050 Hz |
| flite-slt | flite-slt-helper | libflite.so.1 and libflite_cmu_us_slt.so.1 | 16000 Hz |
| rhvoice-en-US | rhvoice-en-US-helper | libRHVoice.so.5 and the Slt voice | 24000 Hz |
| dectalk-en-US | dectalk-piper | Separately licensed DECtalk engine and English dictionary | 11025 Hz |

Other model paths go to the real Piper executable at `/opt/rpt-advanced-tts/piper` with its eSpeak data directory. The DECtalk selector fails quietly unless its dedicated `dectalk/bin/say` is executable. It runs in the engine directory, uses private libraries from `dectalk/lib`, and sends literal text through an anonymous memory file. Normal speed maps to 180 words per minute, with a 75–600 WPM range. The helper treats square brackets as spoken words and replaces characters outside Windows-1252 with a question mark.

Run `sh -n piper` to check the dispatcher. For a dependency-free check of the installed language helpers, run `./pico-piper --help`, `./espeak-ng-speech --help`, `./flite-slt-helper --help`, and `./rhvoice-en-US-helper --help` from this directory. The command below checks PicoTTS through the dispatcher in a test environment.

```sh
printf '%s\n' 'Node,5,2,4,9,5,1 is ready.' |
    /usr/bin/piper --model /opt/rpt-advanced-tts/voices/picotts-en-US \
        --output_raw --length_scale 001.000000 > utterance.s16le
test -s utterance.s16le
```
