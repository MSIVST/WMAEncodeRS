# WMA1 Rust port

The encoder, coefficient tables, and ASF packet writer are an LGPL-2.1-or-later
port of selected FFmpeg n9.1 code, pinned to commit
`74e4393595cf2b5857f0da925c4e0dd74ea306e5`. The sources are
`libavcodec/wmaenc.c`, `wma.c`, `wmadata.h`, `wma_common.c`,
`wma_freqs.c`, `aactab.c` (zero scale-factor delta), and
`libavformat/asfenc.c`. Copyright holders include Michael Niedermayer,
the FFmpeg Project, Fabrice Bellard, Oded Shimon, and Maxim Gavrilov. See
COPYING.LGPLv2.1.

Changes made December 2, 2026 include the Rust translation, WMA1-only profile,
FFT-based forward transform, count-only rate control, fixed-size audio-only
ASF packets, and a final overlap flush.

This copy builds as a library linked into WMAEncodeRS. Its source and license
are kept in this directory.
