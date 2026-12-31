// Courtesy tone recipes use the existing frequency/duration sequence format.
export const courtesyTonePresets = [
  // ACC manuals and archived factory settings. Match sequences by sound rather than set number.
  // https://www.repeater-builder.com/acc/pdfs/acc-rc-85-manual.pdf#page=79
  // https://www.repeater-builder.com/acc/pdfs/acc-rc-850-courtesy-tones-factory.pdf
  // https://www.repeater-builder.com/tech-info/courtesy-tones.html
  { id: 'beep', sequence: '880/100' },
  { id: 'boop', sequence: '440/100' },
  { id: 'bumble-bee', sequence: '330/100, 495/100, 660/100' },
  { id: 'bumble-bee-quick', sequence: '330/75, 495/75, 660/75' },
  { id: 'comet', sequence: '500/200, 750/100' },
  { id: 'duncecap', sequence: '440+500/200, 350+440/200' },
  { id: 'link-1', sequence: '660/120' },
  { id: 'link-2', sequence: '250+660/100' },
  { id: 'long-660', sequence: '660/580' },
  { id: 'morse-b', sequence: '660/144, silence/48, 660/48, silence/48, 660/48, silence/48, 660/48' },
  { id: 'morse-k', sequence: '660/144, silence/48, 660/48, silence/48, 660/144' },
  { id: 'morse-n', sequence: '660/144, silence/48, 660/48' },
  { id: 'piano-chord', sequence: '660+880/100' },
  { id: 'shooting-star', sequence: '800/200, 540/100' },
  { id: 'stardust', sequence: '750/120, 880/80, 880+1200/80' },
  { id: 'yellow-jacket', sequence: '330/50, 500/50, 660/50' },

  // Link Communications programming tables. Pauses are in milliseconds.
  // https://www.qsl.net/k/kk7vn/pdx_ham/manuals/club_177.pdf#page=93
  { id: 'audible-ring', sequence: '440+480/400, silence/400' },
  { id: 'cover-tone', sequence: '440/200, silence/300' },
  { id: 'dial-tone', sequence: '350+440/100, silence/100' },
  { id: 'high-low-beep', sequence: '665/100, 500/100' },
  { id: 'low-high-beep', sequence: '500/100, 665/100' },

  // Arcom factory programs and examples. The independent delay before segment 1 is excluded.
  // https://www.arcomcontrollers.com/WebRCP/ctones.php?port=0&tab=ct
  // https://www.arcomcontrollers.com/documents/rc210/rc2108_06manual.pdf#page=51
  { id: 'chords-rise', sequence: '550+1080/75, silence/25, 880+1000/75' },
  { id: 'chords-rise-slow', sequence: '660+880/75, silence/75, 880+1000/50' },
  { id: 'chord-440-660', sequence: '440+660/100' },
  { id: 'short-1000-75', sequence: '1000/75' },
  { id: 'warble-rise', sequence: '530+535/40, silence/25, 695+700/40, silence/25, 900+905/40' },
  { id: 'warble-fall', sequence: '900+905/40, silence/25, 695+700/40, silence/25, 530+535/40' },
  { id: 'warble-long', sequence: '391+392/200, silence/10, 359+660/200, silence/10, 523+524/200' },
  { id: 'warble-short', sequence: '600+610/75' },
  { id: 'warble-high-low', sequence: '1000+1005/100, silence/25, 695+700/100' },

  // NHRC manuals and manufacturer firmware default table.
  // https://www.repeater-builder.com/nhrc/manuals/current/nhrc-3.1-manual.pdf#page=52
  // https://github.com/nhrc-net/NHRC_Repeater_Controllers/blob/main/nhrc-3.1/sw/nhrc-3_1.asm#L4753
  // https://www.worldradiohistory.com/Archive-DX/73-magazine/73-magazine-1998/73-magazine-09-september-1998.pdf#page=32
  // https://mattnik.andropov.org/nhrc4prog/nhrc4prog.php
  { id: 'beep-boop', sequence: '880/100, silence/100, 440/100' },
  { id: 'double-beep', sequence: '880/100, silence/100, 880/100' },
  { id: 'two-rising-notes', sequence: '659.3/100, 784/100' },
  { id: 'three-rising-notes', sequence: '659.3/100, 784/100, 1108.7/100' },
  { id: 'four-rising-notes', sequence: '659.3/50, 784/50, 987.8/50, 1174.7/50' },
  { id: 'three-falling-notes', sequence: '1174.7/100, 987.8/100, 830.6/100' },
  { id: 'four-falling-notes', sequence: '1174.7/50, 987.8/50, 784/50, 622.2/50' },
  { id: 'controller-unlocked', sequence: '1975.5/100, 987.8/100, 1975.5/100, 987.8/100' },
  // https://www.repeater-builder.com/nhrc/manuals/obsolete/nhrc-2_manual-rev-e.pdf#page=5
  // https://github.com/nhrc-net/NHRC_Repeater_Controllers/blob/main/nhrc-2/sw/nhrc2-24.asm#L37
  { id: 'beep-874', sequence: '873.9/200' },

  // S-COM factory 60 ms tones and programming examples.
  // https://www.rmham.org/wp-content/uploads/2020/04/SCOMControllerTraining_170212.pdf#page=130
  // https://studylib.net/doc/18713036/5k-users-manual-v2.0---s
  // https://www.manualzz.com/doc/1782811/real-phone-corporation-r11c-owner-s-manual
  { id: 'short-440', sequence: '440/60' },
  { id: 'short-500', sequence: '500/60' },
  { id: 'short-525', sequence: '525/60' },
  { id: 'short-659', sequence: '659/60' },
  { id: 'short-784', sequence: '784/60' },
  { id: 'short-988', sequence: '988/60' },
  { id: 'short-1175', sequence: '1175/60' },
  { id: 'short-1397', sequence: '1397/60' },
  { id: 'short-1568', sequence: '1568/60' },
  { id: 'short-1760', sequence: '1760/60' },
  { id: 'short-1976', sequence: '1976/60' },
  { id: 'double-high', sequence: '1046/60, silence/80, 1046/60' },
  { id: 'three-rising-beeps', sequence: '500/120, 700/120, 900/120' },

  // CAT programming examples.
  // https://www.repeater-builder.com/cat-auto/cat-manuals/c250manual.pdf#page=37
  // https://www.repeater-builder.com/cat-auto/pdfs/cat-1000-manual-full.pdf#page=49
  // https://www.repeater-builder.com/cat-auto/pdfs/cat-1000-manual-full.pdf#page=60
  { id: 'slow-rise', sequence: '440/100, silence/50, 660/150, silence/100, 880/200' },
  { id: 'slow-rise-high', sequence: '800/100, silence/50, 1000/150, silence/100, 1200/200' },
  { id: 'beep-800-150', sequence: '800/150' },
  { id: 'beep-1000-150', sequence: '1000/150' },

  // Micro Computer Concepts factory tail beep and programming examples.
  // https://www.repeater-builder.com/mcc/rc-1000-manual-text.html
  // https://www.repeater-builder.com/mcc/rc-100-man-v3_7.txt
  { id: 'four-step-fall', sequence: '1000/100, 500/100, 330/100, 250/100' },
  { id: 'four-step-rise', sequence: '250/100, 330/100, 500/100, 1000/100' },
  { id: 'broken-rise', sequence: '1000/100, silence/100, 330/100, 500/100' },
  { id: 'beep-500-200', sequence: '500/200' },

  // Pacific Research RI-100/200 and RI-300e courtesy examples and factory choices.
  // https://www.repeater-builder.com/pacres/pdfs/ri-100-um.pdf#page=29
  // https://www.repeater-builder.com/pacres/pdfs/ri-200-um-v2_02.pdf#page=34
  // https://www.repeater-builder.com/pacres/pdfs/ri-300-um-v3_11.pdf#page=73
  { id: 'four-dtmf-pitches-up', sequence: '697/50, 770/50, 852/50, 941/50' },
  { id: 'four-dtmf-pitches-down', sequence: '941/50, 852/50, 770/50, 697/50' },
  { id: 'unlock-courtesy', sequence: '1633/100, silence/50, 852/100' },
  { id: 'unlock-courtesy-long', sequence: '1633/150, silence/50, 852/150' },
  { id: 'weak-signal', sequence: '440+480/100' },
  { id: 'unlock-high-low', sequence: '1600/100, silence/20, 600/100' },
  { id: 'single-link-beep', sequence: '600/70' },
  { id: 'double-link-beep', sequence: '600/70, silence/70, 600/70' },
  { id: 'triple-link-beep', sequence: '600/70, silence/70, 600/70, silence/70, 600/70' },

  // Creative Control, Zetron, and Hamtronix controller guides.
  // https://www.repeater-builder.com/ccp/pdfs/ccp-src-10-manual.pdf#page=37
  // https://www.repeater-builder.com/zetron/pdfs/zetron-748-technical-manual.pdf#page=126
  // https://www.repeater-builder.com/zetron/pdfs/zetron-45-manual.pdf#page=55
  // https://www.repeater-builder.com/zetron/pdfs/zetron-40-system-patch-instruction-manual.pdf#page=49
  // https://www.hamtronix.com.br/ele2k5_252_us.pdf#page=9
  // https://ntrs.nasa.gov/api/citations/19760015149/downloads/19760015149.pdf?attachment=true#page=143
  { id: 'long-beep', sequence: '1000/600' },
  { id: 'long-boop', sequence: '800/600' },
  { id: 'over', sequence: '1200/50' },
  { id: 'short-540-75', sequence: '540/75' },
  { id: 'short-1000-50', sequence: '1000/50' },
  { id: 'short-500-50', sequence: '500/50' },
  { id: 'quindar', sequence: '2475/250' },

  // Distinct app_rpt courtesy tones. Overall level uses the console's courtesy level in place of app_rpt amplitudes.
  // https://allstarlink.github.io/adv-topics/courtesytones/
  // https://portal-devel.allstarlink.org/telemetry-builder/
  { id: 'piano-chord-long', sequence: '660+880/150' },
  { id: 'boop-longer', sequence: '440/150' },
  { id: 'beep-550', sequence: '550/150' },
  { id: 'beep-660', sequence: '660/150' },
  { id: 'beep-880-long', sequence: '880/150' },
  { id: 'chord-440-660-long', sequence: '440+660/150' },
  { id: 'chord-700-1100', sequence: '700+1100/150' },
  { id: 'link-double-high', sequence: '1633/50, silence/30, 1209/50' },
  { id: 'link-remote-transmit', sequence: '1633/50, silence/80, 1209/50' },
  { id: 'link-remote-monitor', sequence: '1209/50' },
];
