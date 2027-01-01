// The private AIR bit reader, tested against a bit-at-a-time reference without exposing
// new API. Exact-sized buffers exercise the unaligned load and the truncated tail.
#include "RgfxAirArguments.cpp"

#include <cstdio>
#include <cstdlib>
#include <vector>

int main()
{
	uint64_t cases = 0;
	for (unsigned pattern = 0; pattern < 4; ++pattern) {
		for (size_t n = 0; n <= 56; ++n) {
			std::vector<uint8_t> bytes(n + 3);
			uint8_t *p = bytes.data() + 3;
			uint32_t rng = 0x913674u;
			for (size_t i = 0; i < n; ++i) {
				rng = 1664525u * rng + 1013904223u;
				p[i] = pattern == 0 ? 0 : pattern == 1 ? 255 : pattern == 2 ? 0xa5 : rng >> 24;
			}
			for (size_t start = 0; start <= n * 8; ++start) {
				for (unsigned width = 0; width <= 65; ++width) {
					Bits bits(p, n);
					bits.skipTo(start);
					const bool valid = width <= 64 && start + width <= n * 8;
					uint64_t expected = 0;
					if (valid) {
						for (unsigned k = 0; k < width; ++k)
							expected |= uint64_t((p[(start + k) / 8] >> ((start + k) % 8)) & 1) << k;
					}
					if (bits.read(width) != expected || bits.ok() != valid ||
					    bits.pos() != (valid ? start + width : n * 8)) {
						std::fprintf(stderr, "air_bits_test: mismatch (%zu bytes, bit %zu, width %u)\n",
						             n, start, width);
						return EXIT_FAILURE;
					}
					++cases;
				}
			}
		}
	}
	std::printf("air_bits_test: OK (%llu cases)\n", static_cast<unsigned long long>(cases));
}
