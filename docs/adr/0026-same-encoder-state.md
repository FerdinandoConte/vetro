# ADR-0026: HIL runs that send frames of another size are not compared

Status: Accepted · 2026-12-25 (owner) · Amends [ADR-0018](0018-hil-gate-rule.md) (one more condition for the gate and for the baseline; the rest stands)

## Context
On the same moving `gpu-bars` picture, QSV sends P-frames of about 15 KB, or of 0.3 to 1.5 KB (#218). The small state begins with the first keyframe of a new encoder (stream start, bitrate change). In the runs looked at it ended with the next keyframe on the running encoder, but not every new encoder shows it, and at 7.5 Mbit/s run 997 got small again 40 frames after such a keyframe. The decoded picture is right in both states. The cause inside the encoder is not known; FFmpeg's command line alone shows the same two states, and a keyframe forced on the running encoder starts the large one (#218). A bitrate cut makes the frames smaller too.

Which state a run is in depends on when keyframes are requested, so mostly on losses. Three runs of 2026-12-25 had 0 %, 38 % and 47 % small P-frames. In run 991 a small frame was 2 datagrams and a full one 12. In runs 991 and 997 the median `total` was 3 to 4 ms lower on the small frames (#218). So a run can look faster, or hide a regression, with no change in the code.

## Decision
1. **Not comparable:** a run whose mean P-frame size after the warm-up differs from the baseline's by more than 10 %. This one number covers small frames, a run with nothing else, and bitrate cuts.
2. **Gate:** in such a run the stages are not judged (check B). **The SLO cap (check A) still counts:** over the cap the run is UNCONFIRMED, and FAIL when the rerun is over the same cap, as in ADR-0018. Under the cap it is INCOMPLETE. It never passes, and as the confirming rerun it does not excuse the first failure.
3. **INCOMPLETE is not a pass.** A PR whose run stays INCOMPLETE does not merge.
4. **If a rerun is not comparable again,** main's commit runs once against the same baseline, as ADR-0018 does after a setup change.
   - Main is not comparable either: the setup moved, and the baseline is refreshed.
   - Main is comparable: the PR changed the frame sizes and has to explain it. There is no refresh to make it pass. A wanted change is handled like ADR-0018's deliberate slowdown: the PR carries the new baseline, and the owner approves it there.
5. **Baseline:** each run is compared the same way with the first of the five, and refused if it differs. `bench/baseline.json` keeps each run's mean size.
6. The summary also shows the share of small ("shrunken") P-frames and `total` over the full-size frames. They explain a run; they never gate. The definition is in `tools/hil/README.md`.

## Consequences
- **Cost:** machine time for the reruns, about 7 minutes each (the interval between the unattended runs of 2026-12-25). The PC must have been idle for 10 minutes and the tablet on and connected. The unattended runs pair by themselves with a local script; `run-hil.ps1` itself still asks for the Pair tap. How often a rerun is needed is not known: at a cap of 15 Mbit/s with the PC idle two of five runs would not have been comparable, both also NOISY, and none of the nine valid runs of that day. With random losses a run can be not comparable several times in a row.
- An encoder change that makes frames over 10 % smaller, for the same picture, needs a new baseline. That is wanted: the network then carries another load.
- Without a baseline nothing is compared, and the figures are only shown.
- The schema stays 2: no baseline has been written yet.
- **The 10 %:** a judgement call, checked on the runs of 2026-12-25. The nine valid ones (main, and PR #207 at 15 and 25 Mbit/s) have the same mean, 14,947.5 B; 991 and 997 are 38 and 47 % below it. A run with up to about 10 % of small frames is still compared.

## Alternatives
- **Compare the share of shrunken frames** (the first version of this proposal): does not notice a cut to 7.5 Mbit/s with frames of 3 KB, five times smaller than before it.
- **Compare only the full-size frames:** they are a selection. A small frame also empties the queue for the next one.
- **Leave out the SLO cap too:** a run over 80 ms with smaller frames is a clear failure, and ADR-0018 applies the cap whatever the baseline says.
- **Always put the encoder in the same state** (a forced keyframe after each new encoder): changes the product, or measures something the product does not do. Discussed in PR #219, not decided here.

## Per il proprietario
**Il problema.** Per misurare la velocità facciamo scorrere sempre lo stesso disegno. A volte il codificatore video del PC lo spedisce con immagini circa 30 volte più leggere. Il disegno arriva giusto, ma quelle immagini arrivano 3 o 4 millesimi di secondo prima, senza che il programma sia migliorato. Così la prova sembra più veloce, e potremmo non accorgerci di un peggioramento.

**Che cosa cambia.** Se il peso medio delle immagini è diverso di oltre il 10 % da quello della base di confronto, la prova non vale come "superata" e si ripete. Il limite fisso (30 ms di solito e 80 ms nel caso peggiore su 100, via Wi-Fi) conta comunque: chi lo supera non passa. Se anche la ripetizione è diversa, si prova la versione di prima, per capire se dipende dalla modifica o dal PC.

**Quanto costa.** Circa 7 minuti per ogni prova in più, e non so quante ne serviranno. Il PC deve essere fermo da almeno 10 minuti e il tablet acceso e collegato. Nelle prove automatiche non devi toccare "Pair"; se una prova la lanci tu, sì. Se una modifica cambia apposta il peso delle immagini, ti chiederò di approvare la nuova base di confronto.

**La decisione:** sì, del proprietario, il 25 dicembre 2026.
