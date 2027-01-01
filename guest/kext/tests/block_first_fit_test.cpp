// The cached no-gap prefix must return exactly the old linear first fit, including after
// alignment, an interior removal, or a client close. Runs as a native test with no kernel SDK.
#include "RgfxBlockTable.hpp"
#include "check.hpp"

namespace {
constexpr uint32_t N = 96;
constexpr uint64_t P = kRgfxBlockPage;
struct Fixture {
	RgfxBlock blocks[N] = {};
	RgfxBlockTable t = {blocks, 0, N, P, 513 * P, 0, 32 * P, 8, 0, 0, 0, 0};
};
const char owners[5] = {};
uint32_t next(uint32_t &s)
{
	s = 1664525u * s + 1013904223u;
	return s;
}
RgfxBlockResult walk(const RgfxBlockTable &t, uint64_t size, uint64_t align, bool reserve,
                     uint64_t &offset)
{
	const uint64_t end = reserve ? t.end : t.end - t.reserveBytes;
	if (size > end - t.start)
		return kRgfxBlockNoSpace;
	if (t.count >= (reserve ? t.capacity : t.capacity - t.reserveEntries))
		return kRgfxBlockTableFull;
	uint64_t at = t.start;
	for (uint32_t i = 0; i <= t.count && at < end; i++) {
		const uint64_t from = rgfxBlockAlignUp(at, align);
		const uint64_t to = i < t.count && t.blocks[i].offset < end ? t.blocks[i].offset : end;
		if (from <= to && size <= to - from) {
			offset = from;
			return kRgfxBlockOk;
		}
		if (i < t.count)
			at = t.blocks[i].offset + t.blocks[i].size;
	}
	return kRgfxBlockNoSpace;
}
}

int main()
{
	Fixture f;
	auto &t = f.t;
	uint32_t seed = 71327;
	for (uint32_t step = 0; step < 120000; ++step) {
		const uint32_t op = next(seed) >> 24;
		const auto *owner = &owners[(next(seed) >> 15) % 5];
		if (op < 2) {
			rgfxBlockFreeOwner(t, owner);
		} else if (op < 72 && t.count) {
			rgfxBlockRemove(t, (next(seed) >> 8) % t.count);
		} else {
			const uint64_t size = (1 + ((next(seed) >> 16) % 14)) * P;
			const uint64_t align = P << ((next(seed) >> 20) % 5);
			const bool reserve = owner == &owners[0];
			uint64_t expected = 0, actual = 0;
			const auto want = walk(t, size, align, reserve, expected);
			const auto got = rgfxBlockAlloc(t, owner, 1, size, align, &actual, nullptr, reserve);
			check(got == want && actual == expected, "same status and offset as first fit");
		}
		uint64_t end = t.start;
		check(t.packed <= t.count, "cached prefix is in the table");
		for (uint32_t i = 0; i < t.packed; i++) {
			check(t.blocks[i].offset == end, "not a byte free in the cached prefix");
			end += t.blocks[i].size;
		}
	}
	std::printf("block_first_fit_test: OK (%d checks)\n", checks);
}
