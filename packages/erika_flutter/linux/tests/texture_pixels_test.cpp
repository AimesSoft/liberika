#include "../texture_pixels.h"

#include <cstdlib>
#include <future>
#include <thread>
#include <utility>

static void Require(bool value) {
  if (!value) std::abort();
}

int main() {
  erika::TexturePixelPool pool;
  auto published = pool.Acquire(65, 37);
  auto* original = published->rgba.data();
  published->rgba[41] = 99;
  auto in_flight = published;
  published.reset();
  auto pending = pool.Acquire(65, 37);
  Require(pending->rgba.data() != original);
  Require(in_flight->rgba[41] == 99);

  // Only the final raster-thread release makes the allocation available.
  std::thread raster([held = std::move(in_flight)]() mutable {
    Require(held->rgba[41] == 99);
    held.reset();
  });
  raster.join();
  auto next = pool.Acquire(37, 65);
  Require(next->rgba.data() == original && next->width == 37 && next->height == 65);
  Require(next->rgba.size() == 65 * 37 * 4);

  // A late release from a previous surface must not replace a new spare.
  auto resized = pool.Acquire(4, 2);
  pending.reset();
  Require(resized->rgba.size() == 32);
  auto* replacement = resized->rgba.data();
  resized.reset();
  next.reset();
  auto reused = pool.Acquire(4, 2);
  Require(reused->rgba.data() == replacement);
  pool.Clear();
  reused->rgba[0] = 7;
  auto attached = pool.Acquire(4, 2);
  Require(attached->rgba.data() != reused->rgba.data());
  Require(reused->rgba[0] == 7);

  // A raster frame may outlive the player.
  std::shared_ptr<erika::TexturePixels> detached;
  {
    erika::TexturePixelPool temporary;
    detached = temporary.Acquire(4, 3);
    detached->rgba[47] = 8;
  }
  Require(detached->rgba[47] == 8);
  detached.reset();

  // Reclaim while acquiring, resizing and retiring surfaces on the owner.
  std::promise<void> start;
  auto signal = start.get_future();
  std::vector<std::shared_ptr<erika::TexturePixels>> released;
  for (size_t i = 0; i < 256; ++i) released.push_back(pool.Acquire(4, 2));
  std::thread consumer([frames = std::move(released), &signal]() mutable {
    signal.wait();
    frames.clear();
  });
  start.set_value();
  for (int i = 0; i < 256; ++i) {
    const auto frame = pool.Acquire(4, 2);
    Require(frame->rgba.size() == 32 && frame->rgba.data() != attached->rgba.data());
    if (i == 128) pool.Clear();
  }
  consumer.join();

  for (uint32_t side : {0u, UINT32_MAX}) {
    try {
      pool.Acquire(side, side);
      std::abort();
    } catch (const std::length_error&) {}
  }
}
