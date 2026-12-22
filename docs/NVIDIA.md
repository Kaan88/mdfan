# NVIDIA fan control and native Fan Stop

Experimental, default off. The existing motherboard engine must be controlling
a supported board. This feature targets all fans reported by NVML for device 0.

1. On **Curves**, select a profile whose input is GPU core. Use a dedicated
   profile to avoid changing any motherboard fans sharing a curve.
2. Set the cool end to 0% for native Fan Stop. A 0% command restores the
   default policy. The card decides whether to stop using temperature, power
   and firmware conditions. This is not a guarantee of zero RPM.
3. Review the whole curve before checking **Control NVIDIA GPU 0 fans** and
   applying. Uncheck and apply to release. Importing a profile never opts in.
   Switching the profile to another sensor clears the assignment.

Positive commands use the card's reported minimum and maximum. At 75 °C or
higher the engine requests the maximum immediately and holds it until the card
reads 70 °C or lower, then follows the curve again. Reloading or switching the
configuration, pausing or sleeping does not end the hold early. A missing GPU
reading requests automatic control immediately. If the card is still above 70 °C
when readings return, the hold continues. Existing manual policies block takeover.
Pause, suspend, shutdown and Fan Control detection request automatic mode for
each acquired fan. Check the log for unsupported operations or failed restores.

[NVIDIA's NVML reference](https://docs.nvidia.com/deploy/nvml-api/latest/api/group__nvmlDeviceCommands.html)
describes manual mode and the default-policy call. Manual mode transfers
cooling responsibility to the application. Keep other GPU fan utilities closed.
An abrupt process kill or driver failure can prevent restoration. If control is
unconfirmed, end the load and restart the system before relying on automatic cooling.

## Driver updates

Only the GPU worker loads NVML. The controller runs it in a Windows job that ends when the controller exits. The worker holds a copy of the hardware writer lease. Each temperature or fan request has an 80 ms reply timeout. Initialization can span several polls. A timeout or broken pipe discards the connection and all its replies. The controller waits for that worker to exit before starting another. It normally retries after two seconds, then ten seconds after a minute of failures. A pending manual command allows an earlier recovery attempt.

A driver reinstall can also leave the worker responding without a temperature. The worker reports a missing reading before reopening NVML. It defers reinitialization while a manual fan or an unconfirmed hand-back needs attention. If readings were available before the outage or a same-boot recovery record identified a card and the worker still returns missing readings after two seconds, the controller replaces it using the same retry schedule. This also applies to a replacement started while the driver was unavailable. Systems that have never reported an NVIDIA temperature and have no owned GPU fans retry missing readings within the worker.

Motherboard control continues with the usual missing-sensor protection. GPU fans can remain at their last manual setting while the driver is unavailable. A replacement worker checks the recovery record before polling temperature. It must confirm automatic policy for any recorded fans and get a fresh reading before applying a new manual duty.

## Interrupted control

Before the first manual command to each fan, the engine records the GPU UUID and
fan bit in a volatile machine registry key, `HKLM\SOFTWARE\mdfan\NvidiaRecovery`
(value `PendingV1`). A confirmed automatic policy clears that fan's bit. A process
exit does not clear the record. A full Windows restart discards it.

On a supported board, startup checks the record even without a selected GPU
profile. Recovery waits for NVML and for Fan Control to be absent. It looks up
the recorded UUID, not the current GPU 0. An unreadable record, device mismatch
or unconfirmed policy blocks new GPU commands until recovery succeeds. This
requires the engine to open the motherboard successfully. On exit the controller retries GPU hand-back for up to about 1.5 seconds after motherboard cleanup. Maintenance waits for both the supervisor and the writer lease. The supervisor can restart a failed controller, but cannot restore GPU policy itself. Other GPU utilities must remain closed. A crash can leave the last
speed active until recovery. Stop workloads and restart Windows if in doubt.

For owner verification, capture timestamped temperature, requested duty, policy
and RPM per fan before and after enabling a positive curve at idle, pausing,
resuming, disabling the profile and exiting. Compare with the engine's log:
fan mask 0x3 means fans 0 and 1. Verify normal hand-back first. For a later
interrupted run, look for **NVIDIA startup recovery: automatic policy confirmed**
before any fresh manual takeover. Do not publish the GPU UUID.

## Verification

Windows subprocess tests simulate a native failure exit code, stalled initialization, a hung poll, a wrong reply and a lost manual command. They do not update a driver or exercise NVML. To verify on hardware, record the controller PID and motherboard readings across a driver update with GPU fan control disabled. Check for uninterrupted motherboard ticks, missing GPU readings during the outage and fresh readings after reconnection. Verify manual-policy recovery separately under supervision.

Synthetic devices cover multiple fans, range clamping, external ownership,
partial failure and restoration retries. The daemon tests cover cooling,
missing samples, pause, sleep, Fan Control takeover and exit. The hold between
75 °C and 70 °C is built and unit-tested, not run on hardware. On the MSI Z790 system the owner confirmed both fans entered manual policy at
60%, responded audibly and returned to automatic on pause and normal exit.
A separate combined build recorded automatic policy and zero RPM on a modified-VBIOS
RTX 4060. This does not verify a manual-to-stop transition. Hardware checks of
interrupted recovery and sleep/wake remain outstanding. Control is experimental
and disabled by default.
