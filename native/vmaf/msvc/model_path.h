// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
// SPDX-FileCopyrightText: 2026 Bartosz Tomczyk <bartekplus@gmail.com>
#pragma once
#include <stdio.h>
#include <stdlib.h>
#include <windows.h>

// Studio supplies a UTF-8 path. The narrow CRT file API uses the system code page.
static FILE *open_model_utf8(const char *path)
{
    int length = MultiByteToWideChar(CP_UTF8, MB_ERR_INVALID_CHARS, path, -1, NULL, 0);
    if (!length) return NULL;
    wchar_t *wide = calloc(length, sizeof(*wide));
    if (!wide) return NULL;
    FILE *model = NULL;
    if (MultiByteToWideChar(CP_UTF8, MB_ERR_INVALID_CHARS, path, -1, wide, length) == length)
        model = _wfopen(wide, L"rb");
    free(wide);
    return model;
}
