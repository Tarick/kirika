# Manual installation with Higgs and audio.cpp

For the usual desktop installation, use the [setup wizard](setup.md). This recipe builds from source and keeps both workers and the model in the checkout.

The tested setup uses Ubuntu 26.04 on x86-64, Rust 1.100, a C compiler, the NVIDIA driver, `nvidia-smi`, WirePlumber (`wpctl`), PipeWire tools (`pw-play`, `pw-record`, `pw-link`, `pw-profiler`), GNU coreutils, curl, tar and `dpkg-deb`. The HTTP examples also use `jq`. See [GPU selection and memory requirements](setup.md#choose-the-gpu) before downloading the model.

If you already have a compatible [audio.cpp worker](https://github.com/0xShug0/audio.cpp/releases/tag/v0.9.9) and [Higgs Audio v3 TTS 4B Q8 GGUF](https://huggingface.co/audio-cpp/audio.cpp-gguf/tree/3992b70f14da9eea86d85097c0105619177096c2/Higgs-Audio-v3-TTS-4B-GGUF), substitute your paths below. This example uses one CUDA worker. For Vulkan, use `--vulkan-engine` with the Vulkan executable.

```sh
cargo build --release --locked
./target/release/kirika setup local --configure-only --backend auto \
  --model .local/models/higgs-audio-v3-tts-4b-q8_0.gguf \
  --cuda-engine .local/cuda/audiocpp_server
```

For a fresh checkout, the following recipe downloads both workers, the private CUDA libraries and the model. Allow about 5.1 GB for the weights plus space for the binaries, archives and Rust build. Review [Boson’s model license](https://huggingface.co/bosonai/higgs-tts-3-4b/blob/main/LICENSE) before use.

<details>
<summary>Download, verify and initialize the tested Linux build</summary>

Run these commands from the project root. The portable Vulkan archive was used on the benchmark machine.

```sh
set -e
cargo build --release --locked
mkdir -p .local/portable .local/models .local/cuda/lib
tag=v0.9.9
base="https://github.com/0xShug0/audio.cpp/releases/download/$tag/audio-$tag"
archive=.local/portable/vulkan-portable.tar.gz
curl -fL --retry 3 -o "$archive" "$base-bin-ubuntu-x64-vulkan-portable.tar.gz"
echo "6c01ed5f6a6a6add1d15978ed91f4e229f0f10bbaa7f4a7eb1dd98f7ad8a4564  $archive" | sha256sum --check
tar -xzf "$archive" -C .local/portable --wildcards ./audiocpp_server ./LICENSE ./model_specs/higgs_audio_tts.json './libggml*.so*'

(
  cd .local/cuda
  curl -fL --retry 3 -o worker.tar.gz "$base-bin-ubuntu-x64-cuda12.8-colab.tar.gz"
  echo '75d16b23bbfa6deca87ce5c9ca3933cf97831f0bbd7b6ea8738feb8b5e078312  worker.tar.gz' | sha256sum --check
  tar -xzf worker.tar.gz ./audiocpp_server ./LICENSE ./model_specs/higgs_audio_tts.json
  curl -fL --retry 3 -o runtime.tar.gz "$base-cudart-ubuntu-x64-cuda12.8.tar.gz"
  echo 'b46bc4a875e74e773a216946a80b57f81c669a7181ec65975aae1d5671cbef41  runtime.tar.gz' | sha256sum --check
  tar -xzf runtime.tar.gz -C lib
  curl -fL --retry 3 -o nccl.deb 'https://developer.download.nvidia.com/compute/cuda/repos/ubuntu2404/x86_64/libnccl2_2.25.1-1+cuda12.8_amd64.deb'
  echo '6f5e4ae46de66133bc9699338b5a60871f3e42e0ad1601563a7612d96812eb3f  nccl.deb' | sha256sum --check
  dpkg-deb --fsys-tarfile nccl.deb | tar -xf - -C lib --strip-components=4 \
    ./usr/lib/x86_64-linux-gnu/libnccl.so.2.25.1 ./usr/lib/x86_64-linux-gnu/libnccl.so.2
)

file=higgs-audio-v3-tts-4b-q8_0.gguf
revision=3992b70f14da9eea86d85097c0105619177096c2
curl -fL --retry 3 -C - -o ".local/models/$file" "https://huggingface.co/audio-cpp/audio.cpp-gguf/resolve/$revision/Higgs-Audio-v3-TTS-4B-GGUF/$file"
echo "cfa5cc01adcd199dfcf1baf0f610aa474cda83418fd1802aa6defa82d956a0e4  .local/models/$file" | sha256sum --check
./target/release/kirika setup local --configure-only --backend auto --model ".local/models/$file" \
  --cuda-engine .local/cuda/audiocpp_server \
  --vulkan-engine .local/portable/audiocpp_server
```

The CUDA 12.8 worker needs [NVIDIA NCCL](https://docs.nvidia.com/deeplearning/nccl/install-guide/index.html) even on a single GPU. The commands extract the native library and its `libnccl.so.2` symlink from NVIDIA's Ubuntu package into the worker's private `lib/` directory. Kirika prepends that directory to `LD_LIBRARY_PATH` for the worker and its probes only. If you already have a compatible system-wide NCCL installation, skip the download, verification and extraction of `nccl.deb`. The private copy takes precedence when present.

</details>

On a fresh setup, Higgs generates the `test` reference automatically. Run `./target/release/kirika serve` to [start the foreground service](notifications.md#run-the-http-service). Setup saves absolute paths. If you move the checkout, rerun `setup local --configure-only` with updated paths. On a machine without desktop audio, use `setup headless --configure-only` and `serve --headless`.
