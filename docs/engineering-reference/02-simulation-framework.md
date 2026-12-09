# Simulation framework {#sec-framework}

This chapter describes how a run is organized: the sequence of a run, the
timestep loop, the zone predictor–corrector, the iteration that couples HVAC
to the zones, warmup, and the component graph. The physics of each term in
the zone balance is in @sec-envelope; sizing runs are in @sec-sizing; the
control logic of each system type is in @sec-controls.

## Run sequence {#sec-run-sequence}

**Source:** `openbse-cli/src/main.rs::main`, `simulate_model`.

A run of one model proceeds as follows. A parametric model expands into
several runs first (`openbse-io/src/parametric.rs`), and an uncertainty
analysis into the runs of its design (@sec-uncertainty); each run follows the
same sequence.

1. Parse the YAML model and validate its cross-references.
2. Read the weather file. It must start on 1 January, hour 1, and cover the
   run period; record $N$ is hour $N$ of a non-leap year (@sec-time).
3. Build the components and the component graph (@sec-graph), the air-loop
   descriptors (`LoopInfo`), DHW systems and radiant panels.
4. Initialize the envelope: geometry, constructions and CTF coefficients for
   the timestep $\Delta t$ (`BuildingEnvelope::initialize`).
5. Size zones, systems and plant from the design days, if any input is
   `autosize` (@sec-sizing). The run stops if an `autosize` value remains
   unresolved.
6. Warm up the envelope (@sec-warmup).
7. Order the plant loops (@sec-plant-order) and precompute the sunlit
   fractions of every surface for the run period
   (`BuildingEnvelope::precompute_solar`, cached in a `.solar` file).
8. Run the timestep loop (@sec-timestep-loop) over the run period.
9. Write outputs, and the run-time check report to the `.err` file
   (@sec-diagnostics).

## Simulation modes {#sec-modes}

Each timestep takes one of three paths.

- **Ideal loads or free float.** Taken when any zone has an ideal-loads
  system, or when the model has no thermostats. The envelope is solved once
  per timestep, and the ideal-loads system inside it (@sec-sizing) meets the
  zones' loads. Air loops, plant loops, VRF and radiant panels are not
  simulated.
- **Coupled envelope and HVAC.** The usual path: the HVAC iteration of @sec-hvac-iteration.
- **HVAC only.** Taken when the model has no envelope. Components are
  simulated once per timestep in graph order (`simulate_hvac`), with the
  setpoints of the model's `controls:` block. DHW systems and exterior
  equipment run as on the coupled path, and every end use reaches its submeter
  through the same routing (`route_submeter_energy`); only zone lighting and
  equipment, which need zones, are absent.

## Timestep loop {#sec-timestep-loop}

**Source:** `openbse-cli/src/main.rs::main`, section 7.

For each hour $H$ of the run period and each timestep $k = 1,\dots,N$ in it,
the weather is interpolated between the previous and current hourly records,

$$
x = x_{H-1} + \frac{k}{N}\left(x_H - x_{H-1}\right),
$$ {#eq-weather-interp}

for dry-bulb temperature, humidity, pressure, wind speed, long-wave
radiation and sky cover (`WeatherHour::interpolate`). Solar irradiance and
wind direction take the current hour's value for the whole hour. At $k = N$
the interpolated values equal the hourly record. @sec-site describes the
weather data.

On the coupled path, one timestep runs as follows.

1. **Start-of-step state.** The zone air temperatures
   $T_z^\text{start}$, humidity ratios, predictor temperatures and loads are
   read from the envelope. The temperatures and modes stay fixed through the HVAC
   iteration and the loads are refreshed from each solve; see @sec-predictor.
2. **Shading control.** Blind and shade deployment is evaluated from the
   previous timestep's surface conditions (`evaluate_blind_control`).
3. **Radiant panels and VRF.** Panel part-load ratios and VRF indoor-unit
   modes are set from the start-of-step loads.
4. **HVAC iteration** (@sec-hvac-iteration), then the corrector solve.
5. **History update.** `BuildingEnvelope::update_bdf_history` shifts each
   zone's temperature and humidity history and each surface's CTF history,
   exactly once per timestep.
6. **Run-time checks and outputs.** The conservation checks read the
   converged state (@sec-diagnostics). Then come the data-center aisle model,
   electrical distribution losses, DHW systems, exterior equipment and
   submeters.

DHW systems run after the zone heat balance. The heat that water heaters
exchange with their ambient zones is therefore applied to those zones on the
next timestep (`dhw_zone_gains`).

## Zone air heat balance in time {#sec-zone-time}

**Source:** `openbse-envelope/src/zone.rs::backward_diff_effective`,
`solve_zone_air_temp`, `solve_zone_air_temp_with_q`; called from
`openbse-envelope/src/heat_balance.rs::solve_timestep`, step 6c.

Each zone's air is one well-mixed node, with capacitance
$C_z = \rho V c_p$ [J/K]. Its energy balance is

$$
\begin{aligned}
C_z \frac{dT_z}{dt}
={}& \sum_i h_{c,i} A_i \left(T_{s,i} - T_z\right)
+ \dot m_\text{inf} c_p \left(T_\text{o} - T_z\right) \\
&+ \dot m_\text{sup} c_p \left(T_\text{sup} - T_z\right)
+ \dot Q_\text{conv} + \dot Q_\text{HVAC},
\end{aligned}
$$ {#eq-zone-ode}

where:

- the sum runs over the zone's surfaces $i$, with inside convection
  coefficient $h_{c,i}$, area $A_i$ and inside surface temperature $T_{s,i}$;
- $\dot m_\text{inf}$ is all outdoor air entering the zone directly
  (infiltration, ventilation, natural ventilation, and outdoor air not
  handled by an air loop), at $T_\text{o}$;
- $\dot m_\text{sup}$ is the HVAC supply air at $T_\text{sup}$;
- $\dot Q_\text{conv}$ is the convective gain to the air: internal gains,
  solar and window gains, and the HVAC-related gains passed in as
  `other_sensible_gains` (duct losses, radiant-panel convection,
  water-heater losses, less lighting and hot-aisle return-air heat);
- $\dot Q_\text{HVAC}$ is the output of an ideal-loads system, and zero
  otherwise.

@sec-envelope defines each term. $\rho$ is evaluated at the weather's
barometric pressure and the zone's current temperature and humidity ratio,
and $c_p$ at its humidity ratio.

### Time discretization {#sec-bdf}

The derivative is replaced by a backward difference of order $k$ over the
zone temperatures at the ends of the last timesteps, $T_n$, $T_{n-1}$,
$T_{n-2}$:

$$
\frac{dT_z}{dt} \approx \frac{a_k}{\Delta t}\left(T_z - \tilde T_k\right),
$$ {#eq-bdf}

with the coefficients of @tbl-bdf. The code folds $a_k$ into an effective
timestep $\Delta t / a_k$, so that every zone solve keeps the first-order
form.

| Order $k$ | $a_k$ | $\tilde T_k$ |
|---|---|---|
| 1 | 1 | $T_n$ |
| 2 | $3/2$ | $(4T_n - T_{n-1})/3$ |
| 3 | $11/6$ | $(18T_n - 9T_{n-1} + 2T_{n-2})/11$ |

: Backward-difference coefficients. {#tbl-bdf}

Substituting @eq-bdf into @eq-zone-ode, with surface temperatures and flows
fixed at their current values, gives the zone temperature at the end of the
timestep:

$$
T_z = \frac{\sum_i h_{c,i} A_i T_{s,i} + \dot m_\text{inf} c_p T_\text{o}
      + \dot m_\text{sup} c_p T_\text{sup} + \dot Q_\text{conv} + \dot Q_\text{HVAC}
      + a_k \frac{C_z}{\Delta t} \tilde T_k}
     {\sum_i h_{c,i} A_i + \dot m_\text{inf} c_p + \dot m_\text{sup} c_p + a_k \frac{C_z}{\Delta t}}.
$$ {#eq-zone-solve}

The order starts at 1 and rises by one with each history update, up to 3.
After warmup the history is reset to the current temperature and the order to
1 (`reset_bdf_history_to_current`). During warmup the order is capped at 1
(@sec-warmup). The zone humidity ratio uses the same scheme with its own
history (@sec-envelope).

**Comparison with EnergyPlus.** @eq-zone-solve with $k = 3$ is EnergyPlus's
default `ThirdOrderBackwardDifference` algorithm
(`ZoneTempPredictorCorrector`, `ZoneSpaceHeatBalanceData::correctAirTemp`):
$T_z = [\,\text{TempIndCoef} + \text{AirPowerCap}(3T_n - \tfrac32 T_{n-1} + \tfrac13 T_{n-2})\,]
/ [\,\tfrac{11}{6}\text{AirPowerCap} + \text{TempDepCoef}\,]$
[@eplus-engref-25-2, "Zone Air Heat Balance Algorithm"]. The two differ in
the following ways:

- **Order ramp.** EnergyPlus applies the third-order form from the first
  timestep, with its history initialized to the starting temperature.
  OpenBSE ramps the order from 1.
- **No alternative algorithms.** OpenBSE has no `AnalyticalSolution` or
  `EulerMethod` options.
- **No capacitance multiplier.** OpenBSE has no zone air capacitance
  multiplier (`ZoneCapacitanceMultiplier:ResearchSpecial`).

## Predictor {#sec-predictor}

**Source:** `heat_balance.rs::solve_timestep` (`temp_no_hvac`, ideal-load
lines); `main.rs::simulate_all_loops` (predictor modes).

Each envelope solve also computes the temperature the zone would reach with
no supply air, which is @eq-zone-solve with $\dot m_\text{sup} = 0$ and
$\dot Q_\text{HVAC} = 0$:

$$
T_z^\text{nf} = \frac{\sum_i h_{c,i} A_i T_{s,i} + \dot m_\text{inf} c_p T_\text{o}
      + \dot Q_\text{conv} + a_k \frac{C_z}{\Delta t} \tilde T_k}
     {\sum_i h_{c,i} A_i + \dot m_\text{inf} c_p + a_k \frac{C_z}{\Delta t}}.
$$ {#eq-free-float}

$\dot Q_\text{conv}$ keeps the HVAC-related gains of the solve, so
$T_z^\text{nf}$ counts the radiant-panel convection and duct losses already
delivered. The air-loop controls take each zone's mode from it:

$$
\text{mode} =
\begin{cases}
\text{heating} & T_z^\text{nf} < T_\text{heat,sp},\\
\text{cooling} & T_z^\text{nf} > T_\text{cool,sp},\\
\text{deadband} & \text{otherwise.}
\end{cases}
$$ {#eq-predictor-mode}

When no free-float temperature is available (a model with no envelope), the mode
comes from the loads instead: heating if the heating load exceeds 10 W and the
cooling load, cooling in the converse case, and otherwise from the zone
temperature against the setpoints.

**Timing.** The first HVAC iteration starts from the free-float temperature
stored by the previous timestep's solve. Its envelope solve then refreshes
the free-float temperature with the current timestep's gains, weather and
surface temperatures, and the mode is held from there on. The first iteration
never counts as converged, so the converged solution always uses the current
timestep's mode. VRF indoor-unit modes refresh at the same point.
`simulation.current_timestep_predictor: false` keeps the previous timestep's
value throughout, which delays the response to a new load by one timestep.

**Load to setpoint.** Each solve also stores a zone's load as a linear
function of the target temperature $T^*$ (`IdealLoadLine`), with the same
storage term and history $\tilde T_k$ as @eq-zone-solve, and with each inside
face following the air:

$$
\begin{aligned}
\dot Q(T^*) ={}&
\left(\sum_i h_{c,i} A_i (1 - \beta_i) + \dot m_\text{inf} c_p + a_k \tfrac{C_z}{\Delta t}\right) T^* \\
&- \sum_i h_{c,i} A_i \left(T_{s,i} - \beta_i T_z'\right) - \dot m_\text{inf} c_p T_\text{o} - \dot Q_\text{conv}
- a_k \tfrac{C_z}{\Delta t}\, \tilde T_k,
\end{aligned}
$$ {#eq-load-line}

positive when heat is needed. $T_z'$ is the air temperature the faces
$T_{s,i}$ were just solved against, and $\beta_i = \partial T_{s,i}/\partial T_z$
is how far face $i$ follows the air within the timestep, from the converged
inside-face balance (@eq-inside-temp) without its damping term, the zone's other
faces responding too through the long-wave exchange (@eq-lw-linear):

$$
\beta_i = \frac{h_{c,i} + h_{r,i}\,\bar\beta_i}{Z_0' + h_{c,i} + h_{r,i}}, \qquad
\bar\beta_i = \frac{\sum_j w_{ij}\beta_j}{\sum_j w_{ij}},
$$ {#eq-surface-beta}

with $Z_0' = Z_0$ ($Z_0 - Y_0$ for an adiabatic face) and the outside face held.
For an unshaded window, $Z_0'$ is the linearised conductance from its inner
glass face to the outdoors through the glazing (@sec-window-hb); a window
behind a deployed shade has $\beta = 0$.
A massless face has $\beta \approx 1$ and a face behind heavy mass $\beta \approx 0$.
$\beta$ is evaluated once per solve (`surface_air_response`).

The controls use $\dot Q(T_\text{sp})$, so delivering that load lands the zone
on setpoint in a transient as well as at steady state, with its faces where
they would then be. The load is refreshed from every envelope solve of the HVAC
iteration; on the first iteration the previous solve's loads are used. The
history is fixed through the HVAC iteration and advances in
`update_bdf_history`. The heating load is $\max(\dot Q, 0)$ at the heating
setpoint and the cooling load $\max(-\dot Q, 0)$ at the cooling setpoint.

The face response keeps the refresh from feeding the iteration's own error back.
With the faces held at $T_{s,i}$ ($\beta = 0$), an iteration that overcools a
light zone leaves cool faces, which read as a heat source and cut the next load,
by $\sum_i h_{c,i}A_i\beta_i$ per kelvin of error. Against a response of
$a_k C_z/\Delta t + \dot m_\text{sup} c_p$ per kelvin, that swing grows wherever
the faces outweigh the air and supply, as on the near-massless ASHRAE 140 CE
cases with a one-hour step. With @eq-load-line the load at setpoint doesn't
depend on where the iteration left the air, to first order, however far the
surface–air passes settle (@sec-surface-hb).

**Comparison with EnergyPlus.** EnergyPlus predicts each zone's load once per
timestep, before the system simulation, with the current timestep's weather,
gains and surface temperatures
(`ZoneSpaceHeatBalanceData::calcPredictedSystemLoad`)
[@eplus-engref-25-2, "Summary of Predictor-Corrector Procedure"]
[@taylor1990]. Holding the mode fixed through the system iteration matches
EnergyPlus. E+ evaluates the predictor before any HVAC runs, where OpenBSE
needs one iteration to get it. E+ holds the surfaces at their state against
the previous zone air temperature, which is @eq-load-line with $\beta = 0$
and $T_{s,i}$ from that state; OpenBSE's faces respond to the zone air within
the timestep, so its load is the one that holds the setpoint with the faces
following. The two agree for heavy constructions ($\beta \to 0$).

## HVAC–zone iteration {#sec-hvac-iteration}

**Source:** `main.rs::main`, "Predictor-Corrector HVAC-Envelope Iteration".

On the coupled path, HVAC and zones are iterated to a fixed point within the
timestep. Iteration $m = 0, 1, \dots$ runs four steps.

1. **HVAC.** `simulate_all_loops` builds each air loop's control signals
   and simulates its components (@sec-controls). It uses:
   - the zone temperatures of the last iteration, $T_z^{(m-1)}$ (or
     $T_z^\text{start}$ when $m = 0$), for AHU-level controls such as
     supply-air reset and the economizer;
   - $T_z^\text{start}$, the predictor modes and the loads to setpoint
     (@eq-load-line) from the last solve, for terminal and unitary control.

   Radiant panels are simulated next, and then the plant loops, which take
   the coil, terminal and panel loads in plant order (@sec-plant-order).
2. **Supply damping.** For $m \ge 1$, each zone's supply is blended with
   the previous iteration's, by mass flow and by mass-weighted temperature
   and humidity:

   $$
   \begin{aligned}
   \dot m^\text{d} &= \tfrac12\left(\dot m^{(m)} + \dot m^{(m-1)}\right),\\
   T^\text{d} &= \frac{\dot m^{(m)} T^{(m)} + \dot m^{(m-1)} T^{(m-1)}}{2\,\dot m^\text{d}},\qquad
   W^\text{d} = \frac{\dot m^{(m)} W^{(m)} + \dot m^{(m-1)} W^{(m-1)}}{2\,\dot m^\text{d}}.
   \end{aligned}
   $$ {#eq-supply-damping}

   VRF and radiant-panel output is not damped.
3. **Envelope solve.** The envelope is solved with the damped supply, VRF
   output, radiant-panel gains, duct losses, water-heater gains and the
   return-air corrections (`BuildingEnvelope::solve_timestep`). Each solve
   reruns the inside surface heat balance, starting from the last zone
   temperatures, and then the zone air balance @eq-zone-solve. The zone
   history $\tilde T_k$ and the CTF histories are not shifted, so every
   solve in the timestep starts from the same past.
4. **Convergence test.** The iteration stops when

   $$
   \max_z \left| T_z^{(m)} - T_z^{(m-1)} \right| \le 0.05\ \text{K},
   $$ {#eq-hvac-convergence}

   or after 10 iterations. Unconverged timesteps are counted and reported
   by the run-time checks (@sec-diagnostics).

**Corrector.** The coils, plant and fuel are booked from the last
iteration. If damping changed any zone's supply in that iteration, the
envelope is solved once more with that iteration's undamped supply. The zone
then receives exactly the heat the coils produced. The HVAC-to-zone delivery
check verifies this every timestep.

**Comparison with EnergyPlus.** EnergyPlus solves the surfaces once per zone
timestep, predicts the zone loads, iterates the air and plant loops against
fixed zone conditions until their node states converge (at most 20
iterations, `HVACManager::SimHVAC`), and then corrects the zone air once
with the converged supply (`HVACManager::ManageHVAC`)
[@eplus-engref-25-2, "Integrated Solution Manager"]. OpenBSE's corrector
step matches it. The differences are deliberate:

- **Implicit coupling.** OpenBSE re-solves the surfaces and the zone air
  within the iteration, so the HVAC sees zone and return conditions that
  respond to its own output. Only control decisions are held at the start
  of the step.
- **Supply damping.** @eq-supply-damping steers the iteration of on/off
  systems toward convergence. It has no EnergyPlus counterpart and no effect
  on the energy booked.
- **Fixed system timestep.** EnergyPlus shortens the system timestep, down
  to 1 minute, when a zone's temperature changes by more than 0.3 K in a
  step (`DataConvergParams::MaxZoneTempDiff`). OpenBSE always uses the zone
  timestep $\Delta t$.

**Assumptions.** Within a timestep, the zone's own response is the only
state that changes. Time-dependent state in the envelope solve therefore
advances once per timestep, in `update_bdf_history`, whatever the number of
solves. Species transport integrates from the start-of-step concentrations on
every solve, so the last solve's flows set the result. The natural-ventilation
open/close decision is made on the first solve from the start-of-step zone
temperature, and held for the rest of the timestep.

## Warmup {#sec-warmup}

**Source:** `main.rs::main` (the timestep loop); `warmup.rs`.

Each zone's air starts at the outdoor air's dry-bulb temperature and humidity
ratio in the first warmup hour (`initialize_zone_air_from_outdoor`), as ASHRAE
140-2023 asks where a program allows it and as EnergyPlus starts zone humidity
(`ZoneAirHumRat = OutHumRat`). Surfaces keep their own start state; the warmup
settles the two together.

Before the run period, the run's first 7 days are repeated, up to 4 times
(28 days), through the same timestep as the run itself: the HVAC iteration,
predictor, plant loops, VRF, radiant panels, duct losses, DHW and lighting
return-air heat all act. Only the results are held back. The BDF order is capped
at 1. A run starting in the year's last week warms up on that last week.

Each repeat is compared with the previous one, day by day and zone by zone. A
repeat converges when, for every zone and day,

$$
\left| T_{z,d}^\text{max} - T_{z,d}^\text{max,prev} \right| \le 0.4\ \text{K},
\quad
\left| T_{z,d}^\text{min} - T_{z,d}^\text{min,prev} \right| \le 0.4\ \text{K},
\quad
\frac{\left| Q_{z,d} - Q_{z,d}^\text{prev} \right|}{Q_{z,d}} \le 0.04,
$$ {#eq-warmup}

for both the peak heating and the peak cooling load $Q$, floored at 100 W. So at
least two repeats run. If the fourth repeat hasn't converged, the `.err` file
gets a warning naming a zone that is still changing, and the run goes ahead.
Afterwards the zone history is reset (@sec-bdf), and the night-cycle timers,
heat-balance accumulators and simulation clock restart.

**Comparison with EnergyPlus.** The test and its tolerances are
`HeatBalanceManager::CheckWarmupConvergence`'s defaults. Two differences are
deliberate:

- **A week, not a day.** EnergyPlus repeats the first day for between 1 and 25
  days. OpenBSE repeats the first week, which settles the weekly schedules too,
  and compares each day with the same day of the previous repeat. It runs at
  least 14 days and at most 28.
- **Warning, not severe.** EnergyPlus logs a severe error on non-convergence
  and also carries on. OpenBSE reports a warning, since severe errors in
  OpenBSE mean results shouldn't be trusted, and a slow-settling building is
  usually only slightly off.

## Component graph {#sec-graph}

**Source:** `openbse-core/src/graph.rs::SimulationGraph`; built by
`openbse-io/src/input.rs::build_graph`.

Every air-side and plant component is a node of a directed graph
(`petgraph::DiGraph`). Consecutive components of an air loop, then its
terminals, are joined by `AirFlow` edges, and consecutive supply components
of a plant loop by `WaterFlow` edges. The `AirToPlant` edge type exists but
is not created. `compute_simulation_order` sorts the graph topologically. If
the graph has a cycle, a modified Kahn's algorithm breaks it at the node with
the most incoming edges.

The graph's order is used only on the HVAC-only path. On the coupled path:

- each air loop runs its components in the order they are listed in the
  model (`LoopInfo::component_names`, `simulate_loop_components`). The first
  component takes the mixed air; each later one takes the previous outlet;
- plant loops are ordered as in @sec-plant-order, and their equipment is
  dispatched by load (@sec-plant).

### Plant-loop order {#sec-plant-order}

Plant loops are simulated in an order that respects their couplings. A loop
runs before any loop it puts heat into, so that heat is part of the other
loop's load:

- a heat exchanger's demand loop runs before its source loop;
- a chilled-water loop runs before its condenser loop;
- a heat-recovery chiller's loop runs before the loop it heats.

The order is a topological sort of these dependencies (Kahn's algorithm).
Loops in a dependency cycle are appended at the end, and see heat from a loop
later in the order on the next HVAC iteration.

## Uncertainty and sensitivity analysis {#sec-uncertainty}

**Source:** `openbse-io/src/uncertainty.rs`, `openbse-cli/src/uncertainty_cli.rs`.

A number marked `!uncertain { value, min, max }` has the base value $x^0 =$
`value` and the range $[a, b] = [$`min`, `max`$]$. Before deserialization the
tag is replaced by the `value` node as written, so a plain run is the run of
the same file with plain numbers. `openbse uncertainty` runs one design over
the $n$ uncertain inputs. Run 0 is always the base case; every run is a full
simulation (@sec-run-sequence) of the model with the run's values written into
its YAML tree.

**One-at-a-time** (`oat`, $2n+1$ runs). Run $2i-1$ sets input $i$ to $a_i$ and
run $2i$ sets it to $b_i$, the others at base. For output $y$ the swing of
input $i$ is

$$
S_i = y(b_i) - y(a_i),
$$ {#eq-ua-swing}

and inputs are ranked by $|S_i|$, the tornado ordering of a local sensitivity
analysis about the base case.

**Full factorial** (`factorial`, $3^n$ runs). Every combination of the levels
$\{x^0_i, a_i, b_i\}$. The main effect of input $i$ is
$\bar{y}\,|_{x_i = b_i} - \bar{y}\,|_{x_i = a_i}$, the mean over the runs at
each level. If `max_runs` is set, a larger design is refused before any run.

**Latin hypercube** (`lhs`; @mckay1979). For $N$ samples, each input's range is
divided into $N$ intervals of equal probability. Sample $k$ of input $i$ is

$$
u_{ik} = \frac{\pi_i(k) + \xi_{ik}}{N}, \qquad x_{ik} = F_i^{-1}(u_{ik}),
$$ {#eq-ua-lhs}

where $\pi_i$ is a random permutation of $0 \ldots N-1$, drawn independently
for each input, and $\xi_{ik}$ is uniform on $[0, 1)$. Each interval of each
input is thus sampled exactly once. $F_i$ is uniform on $[a_i, b_i]$, or
triangular with mode $x^0_i$ (`distribution: triangular`), whose inverse is

$$
F^{-1}(u) = \begin{cases}
a + \sqrt{u\,(b-a)(c-a)} & u < \frac{c-a}{b-a} \\
b - \sqrt{(1-u)(b-a)(b-c)} & \text{otherwise}
\end{cases}, \quad c = x^0.
$$ {#eq-ua-triangular}

With `samples: unlimited` the design is a sequence of independent Latin
hypercubes of `block_size` samples, so every finished block keeps its
stratification. Inputs are ranked by the Spearman rank correlation between
each input's samples and the output (ties take their average rank), a
standard measure of monotone influence for Latin hypercube studies
[@helton2003]. The random numbers come from SplitMix64 [@steele2014], kept in
the engine so a seed gives the same runs on every version.

**Statistics.** For each output the summary gives the base value, minimum,
maximum, mean, sample standard deviation and the 5th, 25th, 50th, 75th and
95th percentiles. A percentile interpolates linearly between order
statistics: $Q(p) = y_{(\lfloor h \rfloor)} + (h - \lfloor h \rfloor)
(y_{(\lfloor h \rfloor + 1)} - y_{(\lfloor h \rfloor)})$ with $h = (m-1)p$
over $m$ sorted values, counted from 0 (type 7 of @hyndman1996). For `lhs`
the statistics are over the samples, with the base run reported separately;
for `oat` and `factorial` they are over the design points, which are not
draws from a probability distribution.

**Outputs** are the annual end uses and fuel totals of the summary report
[kWh] and the building's unmet heating, cooling and total hours, one row per
run in `<stem>_uncertainty_runs.csv`. Rows are appended as runs finish and the
summary is rewritten after each run, so a cancelled analysis keeps every
finished run. A run that fails is recorded with its error and left out of the
statistics.

**EnergyPlus comparison.** EnergyPlus has no built-in uncertainty analysis.
Its `Parametric:*` objects, expanded by the ParametricPreprocessor, give
explicit runs like `parametrics:` here; sampling and ranking are left to
external tools. OpenBSE's designs are built in, so the base model and its
analysis are one file.

**Limitations.** One-at-a-time swings are local: they miss interactions and
non-linearity away from the base case. Factorial main effects use three
levels only. Spearman correlation measures monotone association and
understates non-monotone effects; no variance-based (Sobol) indices or Morris
elementary effects [@morris1991] are computed. Inputs are sampled
independently (no correlation between inputs), and only numbers can be
uncertain, not choices such as a weather file or a component type.

## Known limitations {#sec-framework-limitations}

- No adaptive system timestep (see @sec-hvac-iteration).
