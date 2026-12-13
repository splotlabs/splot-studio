// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
// SPDX-FileCopyrightText: 2026 Bartosz Tomczyk <bartekplus@gmail.com>
#pragma once
#include <intrin.h>

// Both scalar and dispatched objects include these helpers. The x64 baseline
// supports BSR. LZCNT has a different result on processors that decode it as BSR.
static inline int vmaf_clz32(unsigned value)
{
    unsigned long bit;
    return _BitScanReverse(&bit, value) ? 31 - (int)bit : 32;
}

static inline int vmaf_clz64(unsigned long long value)
{
    unsigned long bit;
    return _BitScanReverse64(&bit, value) ? 63 - (int)bit : 64;
}
