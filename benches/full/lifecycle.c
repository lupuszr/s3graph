// macOS process snapshots. All sizes are in bytes, CPU counters in Mach ticks.
#include <libproc.h>
#include <stdint.h>
#include <sys/resource.h>

int lifecycle_sample(int pid, uint64_t *out) {
    struct rusage_info_v4 info = {0};
    if (proc_pid_rusage(pid, RUSAGE_INFO_V4, (rusage_info_t *)&info) != 0)
        return -1;
    out[0] = info.ri_resident_size;
    out[1] = info.ri_phys_footprint;
    out[2] = info.ri_diskio_bytesread;
    out[3] = info.ri_diskio_byteswritten;
    out[4] = info.ri_user_time + info.ri_system_time;
    return 0;
}
