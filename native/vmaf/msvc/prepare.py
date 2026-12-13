# SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
# SPDX-FileCopyrightText: 2026 Bartosz Tomczyk <bartekplus@gmail.com>

"""Adapt the verified libvmaf 3.2.1 scratch tree to the MSVC C11 runtime."""

from pathlib import Path
import shutil
import sys


def replace(file, old, new, count=1):
    path = src / file
    text = path.read_text(encoding="utf-8")
    if text.count(old) != count:
        raise ValueError(f"Check the pinned MSVC adaptation for {file}. Expected {count} matches for {old!r}.")
    path.write_text(text.replace(old, new), encoding="utf-8", newline="\n")


src = Path(sys.argv[1]) / "src"
for header in ("pthread.h", "model_path.h", "leading_zeros.h"):
    shutil.copyfile(Path(__file__).with_name(header), src / header)
replace("thread_pool.c", "static void *vmaf_thread_pool_runner", "static int vmaf_thread_pool_runner")
replace("thread_pool.c", "    return NULL;\n}", "    return 0;\n}")
replace("thread_pool.c", """        pthread_t thread;
        pthread_create(&thread, NULL, vmaf_thread_pool_runner, &p->workers[i]);
        pthread_detach(thread);""", """        thrd_t thread;
        if (thrd_create(&thread, vmaf_thread_pool_runner, &p->workers[i]) != thrd_success) {
            p->n_threads = i;
            vmaf_thread_pool_destroy(p);
            *pool = NULL;
            return -EAGAIN;
        }
        thrd_detach(thread);""")
replace("log.c", "#include <unistd.h>", "#include <io.h>")
replace("feature/mkdirp.c", "#include <unistd.h>", "#include <direct.h>")
for file in ("feature/mkdirp.c", "feature/mkdirp.h"):
    replace(file, "mode_t", "int")

# GNU C treats void pointer offsets as bytes. MSVC requires the element type.
replace("feature/integer_vif.c", "; data += ", "; data = (uint8_t *)data + ", 16)

# Keep the ISA flags local to the same runtime-dispatched objects.
replace("meson.build", "['-mavx', '-mavx2', '-mfma']", "['/arch:AVX2']")
replace("meson.build", "['-mavx512f', '-mavx512dq', '-mavx512bw', '-mavx512cd', '-mavx512vl']",
        "['/arch:AVX512']")
replace("feature/x86/adm_avx2.c", "(__m256i)(_mm256_cmp_ps", "_mm256_castps_si256(_mm256_cmp_ps", 6)
for file in ("feature/x86/adm_avx2.c", "feature/x86/adm_avx512.c"):
    for axis in "hvd":
        for vector in (f"r2_{axis}", f"{axis}_r2"):
            replace(file, f"{vector}[0] + {vector}[1]",
                    f"{vector}.m128i_i64[0] + {vector}.m128i_i64[1]", 2)
# Use the same baseline bit scans in ADM and in the MSVC branch of VIF.
replace("feature/integer_adm.h", '#include "mem.h"', '#include "mem.h"\n#include "leading_zeros.h"')
for file in ("feature/integer_adm.c", "feature/x86/adm_avx2.c", "feature/x86/adm_avx512.c"):
    replace(file, "__builtin_clz(temp)", "vmaf_clz32(temp)")
replace("feature/integer_vif.h", "#include <intrin.h>", '#include "leading_zeros.h"')
replace("feature/integer_vif.h", "(int)__lzcnt(x)", "vmaf_clz32(x)")
replace("feature/integer_vif.h", "(int)__lzcnt64(x)", "vmaf_clz64(x)")

# MSVC has no variable-length arrays. Keep the upstream lengths and release
# both buffers on every exit from the model collection functions.
for file in ("libvmaf.c", "predict.c"):
    replace(file, "char name[name_sz];", "char *name = malloc(name_sz);\n    if (!name) return -ENOMEM;")
    tail = "index_low, index_high);\n\n    return err;" if file == "libvmaf.c" else "index);\n    return err;"
    replace(file, tail, tail.replace("return err;", "free(name);\n    return err;"))
replace("predict.c", "double scores[model_collection->cnt];",
        """if (!model_collection->cnt) return -EINVAL;
    double *scores = calloc(model_collection->cnt, sizeof(*scores));
    if (!scores) return -ENOMEM;""")
for call in ("false, flags);", "&score, true, false, 0);"):
    replace("predict.c", call + "\n        if (err) return err;",
            call + "\n        if (err) { free(scores); return err; }")
replace("predict.c", "percentile(scores, model_collection->cnt, 97.5);",
        "percentile(scores, model_collection->cnt, 97.5);\n    free(scores);")

reader = "read_json_model.c"
replace(reader, '#include "svm.h"', '#include "svm.h"\n#include "model_path.h"')
replace(reader, 'fopen(path, "r")', "open_model_utf8(path)", 2)
replace(reader, "const size_t generated_key_sz = 4 + 1;", "enum { generated_key_sz = 4 + 1 };")
replace(reader, "char cfg_name[cfg_name_sz];", """char *cfg_name = malloc(cfg_name_sz);
    if (!cfg_name) { free((char*)name); return -ENOMEM; }""")
replace(reader, """if (json_next(s) != JSON_STRING)
            return -EINVAL;

        const char *key = json_get_string(s, NULL);
        snprintf(generated_key""", """if (json_next(s) != JSON_STRING) { err = -EINVAL; break; }

        const char *key = json_get_string(s, NULL);
        snprintf(generated_key""")
for call, indent in (("vmaf_read_json_model(&m, &c, s);", 12),
                     ("vmaf_model_collection_append(model_collection, m);", 16)):
    prefix = call + "\n" + " " * indent
    replace(reader, prefix + "if (err) return err;", prefix + "if (err) break;")
replace(reader, 'sprintf((char*)c.name, "%s_%04d", name, ++i);',
        'if (snprintf(cfg_name, cfg_name_sz, "%s_%04u", name, ++i) >= cfg_name_sz) { err = -EINVAL; break; }')
replace(reader, "    free((char*)name);\n    if (!(*model_collection))",
        "    free(cfg_name);\n    free((char*)name);\n    if (!(*model_collection))")
