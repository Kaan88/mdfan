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
higher the engine requests the maximum immediately. A missing GPU reading
requests automatic control immediately. Existing manual policies block takeover.
Pause, suspend, shutdown and Fan Control detection request automatic mode for
each acquired fan. Check the log for unsupported operations or failed restores.

[NVIDIA's NVML reference](https://docs.nvidia.com/deploy/nvml-api/latest/api/group__nvmlDeviceCommands.html)
describes manual mode and the default-policy call. Manual mode transfers
cooling responsibility to the application. Keep other GPU fan utilities closed.
An abrupt process kill or driver failure can prevent restoration. If control is
unconfirmed, end the load and restart the system before relying on automatic cooling.

## Verification

Synthetic devices cover multiple fans, range clamping, external ownership,
partial failure and restoration retries. The daemon tests cover cooling,
missing samples, pause, sleep, Fan Control takeover and exit. Actual NVML
write support, tachometer behavior and native stop remain unverified on hardware.
