// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
// SPDX-FileCopyrightText: 2026 Bartosz Tomczyk <bartekplus@gmail.com>
#pragma once
#include <threads.h>

// libvmaf uses only default attributes and plain mutexes.
typedef mtx_t pthread_mutex_t;
typedef cnd_t pthread_cond_t;
#define pthread_mutex_init(m, attr) mtx_init(m, mtx_plain)
#define pthread_mutex_lock mtx_lock
#define pthread_mutex_unlock mtx_unlock
#define pthread_mutex_destroy mtx_destroy
#define pthread_cond_init(c, attr) cnd_init(c)
#define pthread_cond_signal cnd_signal
#define pthread_cond_broadcast cnd_broadcast
#define pthread_cond_wait cnd_wait
#define pthread_cond_destroy cnd_destroy
