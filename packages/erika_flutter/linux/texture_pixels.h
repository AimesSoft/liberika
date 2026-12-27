#pragma once

#include <cstddef>
#include <cstdint>
#include <limits>
#include <memory>
#include <mutex>
#include <stdexcept>
#include <utility>
#include <vector>

namespace erika {

struct TexturePixels {
  uint32_t width = 1;
  uint32_t height = 1;
  std::vector<uint8_t> rgba{0, 0, 0, 255};
};

// The presenter worker acquires frames. The last reference can be released
// by the worker, the platform loop or Flutter's raster thread. Recycle only
// after that release, never by inspecting a shared_ptr's reference count.
class TexturePixelPool {
 public:
  std::shared_ptr<TexturePixels> Acquire(uint32_t width, uint32_t height) {
    if (!width || !height || width > std::numeric_limits<size_t>::max() / 4 / height) {
      throw std::length_error("Invalid Flutter pixel buffer size");
    }
    const size_t bytes = static_cast<size_t>(width) * height * 4;
    if (!cache_ || cache_->bytes != bytes) {
      cache_ = std::make_shared<Cache>(bytes);
    }

    std::unique_ptr<TexturePixels> pixels;
    {
      std::lock_guard<std::mutex> lock(cache_->mutex);
      pixels = std::move(cache_->spare);
    }
    if (!pixels) {
      pixels = std::make_unique<TexturePixels>();
      pixels->rgba.resize(bytes);
    }
    pixels->width = width;
    pixels->height = height;

    // An older surface or size may outlive its owner. Its last release must
    // not return a stale allocation to a newer generation of the pool.
    std::weak_ptr<Cache> owner = cache_;
    return std::shared_ptr<TexturePixels>(pixels.release(), [owner](TexturePixels* raw) {
      std::unique_ptr<TexturePixels> retired(raw);
      if (auto cache = owner.lock(); cache && cache->bytes <= kMaxSpareBytes) {
        std::lock_guard<std::mutex> lock(cache->mutex);
        if (!cache->spare) cache->spare = std::move(retired);
      }
    });
  }

  void Clear() { cache_.reset(); }

 private:
  // Keep at most one idle RGBA frame, up to UHD. Larger surfaces still draw.
  static constexpr size_t kMaxSpareBytes = 32 * 1024 * 1024;
  struct Cache {
    explicit Cache(size_t size) : bytes(size) {}
    const size_t bytes;
    std::mutex mutex;
    std::unique_ptr<TexturePixels> spare;
  };
  std::shared_ptr<Cache> cache_;
};

}  // namespace erika
