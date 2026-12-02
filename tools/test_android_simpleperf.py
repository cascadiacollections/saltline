"""Tests for tools/android_simpleperf.py's reading of simpleperf's output."""

import unittest

import android_simpleperf as sp

STAT = """\
simpleperf E workload.cpp:36] Running child command in app uid isn't allowed.
Performance counter statistics:

# thread_name      pid    tid            count  event_name       # count / runtime
  GLThread 54      27527  27562  2,180,589,242  instructions:u   # 799.824 M/sec
  AudioTrack       27527  27593     69,065,980  instructions:u   # 235.865 M/sec
  GLThread 54      27527  27582        106,792  instructions:u   # 40.362 M/sec
  GLThread 54      27527  27562  2,042,568,554  cpu-cycles:u     # 0.749639 GHz
  GLThread 54      27527  27582        654,404  cpu-cycles:u     # 0.247329 GHz

Total test time: 7.008234 seconds.
"""

SAMPLES = (
    "GLThread 54\t17672/17690 [003] 6532.043069: 1000 cpu-cycles:u:\n"
    "\t      78b9a26e8 __memcmp_aarch64 (/apex/com.android.runtime/lib64/bionic/libc.so)\n"
    "\t      7801519336 libsalt_line_godot.so[+519336] (/data/app/~~x==/pkg-y==/base.apk!/lib/arm64-v8a/libsalt_line_godot.so)\n"
    "\t      78016be32a libgodot_android.so[+6be32a] (/data/app/~~x==/pkg-y==/base.apk!/lib/arm64-v8a/libgodot_android.so)\n"
    "\n"
    "GLThread 54\t17672/17690 [003] 6532.043181: 3000 cpu-cycles:u:\n"
    "\t      78014c6642 libsalt_line_godot.so[+4c6642] (/data/app/~~x==/pkg-y==/base.apk!/lib/arm64-v8a/libsalt_line_godot.so)\n"
    "\t      7801519336 libsalt_line_godot.so[+519336] (/data/app/~~x==/pkg-y==/base.apk!/lib/arm64-v8a/libsalt_line_godot.so)\n"
    "\n"
    "binder:17672_3\t17672/17685 [000] 6532.05: 9000 cpu-cycles:u:\n"
    "\t      78ab0d7080 android::IPCThreadState::executeCommand(int) (/system/lib64/libbinder.so)\n"
)

NM = """\
00000000004c65cc t backdrop_draw
0000000000519000 T process
00000000005ce9f0 d $d
0000000000519200 t $x
                 U memcmp
"""


class Stat(unittest.TestCase):
    def test_the_thread_that_works_is_chosen_of_those_sharing_a_name(self):
        self.assertEqual(
            sp.busiest(sp.stat_rows(STAT), "GLThread"),
            ("GLThread 54", {"instructions:u": 2_180_589_242, "cpu-cycles:u": 2_042_568_554}),
        )

    def test_no_such_thread_is_none(self):
        self.assertIsNone(sp.busiest(sp.stat_rows(STAT), "RenderThread"))


class Record(unittest.TestCase):
    def test_samples_are_read_with_their_frames_leaf_first(self):
        found = sp.samples(SAMPLES)
        self.assertEqual([(name, count, len(frames)) for name, count, frames in found],
                         [("GLThread 54", 1000, 3), ("GLThread 54", 3000, 2), ("binder:17672_3", 9000, 1)])
        self.assertEqual(found[0][2][0][0], "__memcmp_aarch64")

    def test_an_offset_is_named_by_the_last_function_at_or_before_it(self):
        symbols = sp.Symbols(NM)
        self.assertEqual(symbols.names, ["backdrop_draw", "process"])
        self.assertEqual(symbols.name(0x4C6642), "backdrop_draw")
        self.assertEqual(symbols.name(0x519336), "process")
        self.assertIsNone(symbols.name(0x100))

    def test_a_thread_is_profiled_by_function_alone_and_with_callees(self):
        total, alone, inclusive = sp.profile(sp.samples(SAMPLES), "GLThread", sp.Symbols(NM))
        self.assertEqual(total, 4000)
        self.assertEqual(alone, {"__memcmp_aarch64": 1000, "backdrop_draw": 3000})
        self.assertEqual(inclusive["process"], 4000)
        self.assertEqual(inclusive["libgodot_android.so[+6be32a]"], 1000)

    def test_without_the_library_our_frames_stay_offsets(self):
        _, alone, _ = sp.profile(sp.samples(SAMPLES), "GLThread", None)
        self.assertEqual(alone["libsalt_line_godot.so[+4c6642]"], 3000)

    def test_names_lose_their_hash_and_crate(self):
        self.assertEqual(sp.tidy("salt_line_godot::raster::Canvas::clear::h0123456789abcdef"), "raster::Canvas::clear")
        self.assertEqual(sp.tidy("<salt_line_godot::game::SaltLine as godot_core::x::INode2D>::process"), "<godot_core::x::INode2D>::process")


if __name__ == "__main__":
    unittest.main()
