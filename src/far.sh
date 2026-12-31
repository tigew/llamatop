# Runs on a machine with a llama-server that is reached through SSH, and only reads. It is given to
# `sh -c` in single quotes, so there must be none in here (and no comments after this one).
while :; do
echo "@time $(date +%s.%N)"
echo "@load $(nproc) $(cat /proc/loadavg)"
echo "@stat"
grep -E "^(cpu |btime)" /proc/stat
echo "@mem"
grep -E "^(MemTotal|MemAvailable|SwapTotal|SwapFree):" /proc/meminfo
for f in /sys/fs/cgroup/memory.max /sys/fs/cgroup/memory/memory.limit_in_bytes; do [ -r $f ] && echo "@limit $(cat $f)"; done
for f in /sys/fs/cgroup/memory.current /sys/fs/cgroup/memory/memory.usage_in_bytes; do [ -r $f ] && echo "@used $(cat $f)"; done
echo "@gpu"
nvidia-smi --query-gpu=name,utilization.gpu,memory.used,memory.total,temperature.gpu,power.draw,enforced.power.limit,fan.speed,clocks.gr,clocks.mem,pcie.link.gen.current,pcie.link.width.current,clocks_throttle_reasons.active --format=csv,noheader,nounits 2>&1
echo "@apps"
nvidia-smi --query-compute-apps=pid,used_memory --format=csv,noheader,nounits
for d in /proc/[0-9]*; do
c=
read -r c <$d/comm
case "$c" in llama-server|llama) ;; *) continue ;; esac
echo "@proc ${d#/proc/}"
cat $d/stat
echo "@status"
grep -E "^(VmRSS|RssAnon|RssFile|RssShmem|VmSwap|Threads):" $d/status
grep "^read_bytes" $d/io
u=$(stat -c %u $d)
[ -S /tmp/llamatop-$u/${d#/proc/}.sock ] && echo "@copy /tmp/llamatop-$u/${d#/proc/}.sock"
echo "@args"
tr "\000\n" "\n " <$d/cmdline | sed "s/^/ /"
echo "@env"
tr "\000\n" "\n " <$d/environ | grep -E "^(LLAMA_|LLM_|GGML_|CUDA_|HF_|OMP_)" | sed "s/^/ /"
done
echo "@end"
sleep 2
done
