# ansimax-engine

La API de [`ansimax`](https://github.com/Brashkie/ansimax), con un motor Rust
debajo de los caminos que valen la pena cruzar.

```bash
npm install ansimax-engine
```

```diff
- import { base64Encode, visibleLen, layoutTree } from 'ansimax';
+ import { base64Encode, visibleLen, layoutTree } from 'ansimax-engine';
```

Mismos nombres, mismos contratos, misma salida. Cambiás el import y nada más.

---

## Por qué esto no es "ansimax reescrito en Rust"

Una llamada nativa no es gratis. Antes de que pase cualquier trabajo, cruzar
de JavaScript a Rust por N-API cuesta algo, y en x86_64 Linux ese piso mide
**95,8 ns** — una llamada tipada de napi-rs vacía, que no hace nada.

El propio benchmark de `ansimax` dice que varias de sus funciones cuestan
menos que eso solo en *correr*:

| función | costo | contra un piso de 95,8 ns |
| --- | --- | --- |
| `pipeline/order-10-stages` | 31 ns | el cruce cuesta 3,1x el trabajo |
| `bus/emit-4-handlers` | 38 ns | el cruce cuesta 2,5x el trabajo |
| `formatTime` | 57 ns | el cruce cuesta 1,7x el trabajo |
| `spring/sample` | 71 ns | el cruce cuesta 1,3x el trabajo |
| `visibleLen/box-row` | 136 ns | el cruce se come el 70% de la llamada |

Moverlas a Rust las hace **más lentas**, por rápido que sea el Rust. El costo
es el cruce, y ninguna implementación del otro lado lo devuelve. `visibleLen`
es la función más llamada de toda la librería y es el ejemplo más claro: es
lo primero que uno movería, y es lo que no hay que mover.

Así que este paquete no las mueve. Mueve el trabajo que corre en cientos de
microsegundos, donde 95,8 ns es ruido:

| función | costo | el cruce es |
| --- | --- | --- |
| `base64/48k` | 428 µs | 0,02% |
| `qr/encode-v10` | 717 µs | 0,01% |
| `png/encode-128x96` | 1.599 µs | 0,006% |
| `sixel/encode-128x96` | 7.640 µs | 0,001% |

**Nada se vuelve más lento.** Las funciones por debajo de la línea no se
reimplementan, no se copian y no se envuelven: son `ansimax` mismo,
reexportado. No hay una segunda implementación que pueda derivar.

---

## La frontera, medida como corresponde

El piso de 96 ns por llamada es la mitad de la historia, y la mitad chica.
Pasar un buffer *hacia adentro* es gratis; devolverlo no:

```
tamaño      solo entrada   entrada+salida   costo implícito del retorno
1 KB             0,11 µs          1,44 µs                       1,33 µs
48 KB            0,11 µs         25,71 µs                      25,59 µs
256 KB           0,34 µs        146,84 µs                     146,50 µs
1 MB             0,13 µs        456,08 µs                     455,95 µs
```

La entrada es una vista prestada: plana, no importa el tamaño. La salida es
lineal, unos 0,45 µs por KB. **El cruce no es la llamada, es el buffer de
salida.**

Eso reordena qué conviene mover. No es "las funciones caras", es **las
funciones cuya salida es chica frente a su entrada**:

| | |
| --- | --- |
| gana mucho | `deflate`, `crc32`, `adler32`, `qr`, `medianCut`, `base64Encode` |
| gana | encode de `png`/`sixel` — salida grande, pero con CPU suficiente para pagarla |
| **pierde** | `inflate` de datos incompresibles, **decode** de `png`/`jpeg` |

Inflar 256 KB de bloques *stored* tarda **6,3 µs dentro de Rust y 115 µs
vistos desde JavaScript**. 108 de esos 115 son devolver el resultado. El zlib
de Node pierde igual con esa entrada y por lo mismo: cuando el trabajo *es*
un memcpy, hacerlo nativo agrega un segundo memcpy.

---

## Acelerado hasta ahora

| export | estado | contra `ansimax` |
| --- | --- | --- |
| `base64Encode` | Rust | byte-idéntico |
| `base64Decode` | Rust | nuevo — `ansimax` no tiene decoder |
| `crc32`, `adler32` | Rust | byte-idénticos |
| `inflate`, `inflateRaw` | Rust | byte-idénticos (inflar es determinista) |
| `deflate`, `deflateRaw` | Rust | válido, no byte-idéntico — ver abajo |
| `encodeQR` | Rust | byte-idéntico, cada módulo |
| `medianCutPalette` | TypeScript | sin portar — `cbrt` difiere entre Rust y V8 |

Todo lo demás es `ansimax`, reexportado sin tocar.

### Velocidad

```
                 ansimax TS    ae-core      gana    node zlib
crc32    1 MB      2.222 µs     416 µs     5,34x            -
adler32  1 MB      1.351 µs     316 µs     4,27x            -

inflateRaw
  scanlines-48k     102 µs       50 µs     2,02x       41 µs
  textish-256k      974 µs      312 µs     3,12x      258 µs
  random-256k        78 µs      115 µs     0,68x      131 µs   (todo memcpy; ver arriba)

deflateRaw nivel 6
  scanlines-48k     844 µs       99 µs     8,54x      101 µs
  png-rows-192k   3.222 µs      373 µs     8,63x      359 µs
  textish-256k   13.447 µs    6.587 µs     2,04x    5.087 µs
  source-like     8.810 µs    3.409 µs     2,58x    1.742 µs
  random-128k    10.252 µs    2.488 µs     4,12x    2.294 µs
```

### Ratio

`deflate` es la única función acá que **no** es byte-idéntica, y la razón es
estructural: qué bytes emite un encoder DEFLATE depende de las coincidencias
que eligió buscar. Dos encoders pueden discrepar y tener razón los dos.
Copiar las heurísticas de `ansimax` para igualar sus bytes dejaría a este
encoder topado en el ratio de aquel. Así que el contrato se declara en vez de
insinuarse:

- **válido** en cualquier decoder — gate duro de release, verificado contra
  zlib y `ansimax`, que no produjeron el stream;
- en **niveles 0–6**, más chico que `ansimax` en agregado, sin ningún caso
  más de 0,2% más grande;
- en **nivel 9**, dentro de medio punto para cualquier lado, y hasta **2,5%
  más grande en texto muy repetitivo**.

```
nivel 6          crudo    ansimax    ae-core      zlib   vs ansimax   vs zlib
scanlines-48k   49.152        525        512       516       -2,5%     -0,8%
png-rows-192k  196.608      1.763      1.734     2.138       -1,6%    -18,9%
textish-256k   262.144     25.635     25.525    25.523       -0,4%      0,0%
source-like    200.000      9.551      9.486     9.487       -0,7%     -0,0%
random-128k    131.072    131.087    131.087   131.114        0,0%     -0,0%
```

La diferencia en nivel 9 es honesta y vale nombrarla: `ansimax` le gana
también a **zlib** ahí, así que no es que este encoder vaya atrás de zlib.
Cerrarla necesita parseo óptimo —un camino mínimo por el grafo de
coincidencias bajo los costos de Huffman— y no una cadena de hash más larga.

---

---

## Parseo óptimo

Un matcher lazy decide cada posición contra la siguiente. Eso es local, y las
decisiones locales se acumulan: tomar una coincidencia de 6 bytes acá puede
impedir una de 40 dos bytes más allá, y mirar una posición adelante nunca lo
ve.

Planteado como corresponde es un camino mínimo. Cada offset es un nodo, un
literal es una arista de largo 1, una coincidencia de largo `L` es una arista
de largo `L`, y una arista pesa lo que su símbolo **cuesta de verdad en
bits** bajo el código Huffman que va a usar el bloque. El grafo es un DAG con
aristas que solo van hacia adelante, así que un barrido hacia atrás lo
resuelve exacto — sin cola de prioridad.

Los pesos dependen del código, el código del histograma, y el histograma del
parseo. Así que se itera: parsear con un modelo estimado, construir el código
que ese parseo implica, re-parsear, repetir. Tres rondas; la cuarta no cambió
nada medible.

**No considera 258 aristas por nodo.** DEFLATE codifica un largo como uno de
29 cubos más bits extra, y todos los largos dentro de un cubo cuestan los
mismos bits — así que dentro del cubo el más largo domina: mismo peso, cae
más adelante, y `cost[j]` es no creciente en `j`. Solo 29 candidatos pueden
ganar. Eso es exacto, no heurístico, y recorta 9x sin perder nada.

```ts
deflateRaw(data, { level: 9, optimal: true });
```

```
                 ansimax 9     lazy 9    optimal      opt vs ansimax   vs zlib
textish-256k        23.107     23.389     22.317              -3,42%    -4,84%
source-like          8.885      8.789      8.596              -3,25%    -2,14%
scanlines-48k          512        512        512               0,00%    -0,78%
png-rows-192k        1.705      1.734      1.734              +1,70%   -18,90%
random-128k        131.087    131.087    131.087               0,00%    -0,02%
```

Y lo que cuesta:

```
                 ansimax 9    optimal
textish-256k         75 ms   1.363 ms    18,1x
source-like          12 ms     360 ms    28,8x
```

**Por eso es un flag y no el nivel 9.** Es la relación que tiene zopfli con
zlib: varios por ciento más chico por un orden de magnitud más de tiempo.
Ponerlo en un nivel significaría que el nivel 9 queda más lento que lo que
reemplaza, así que los niveles 0–9 se quedan con el parser lazy y esto vive
detrás de `optimal: true`.

Tampoco es mejor siempre: en `png-rows` pierde 1,7%, porque el parser
considera una sola distancia por posición y en esos datos la ganancia viene
de elegir coincidencias *cercanas* y no largas. Medí antes de activarlo para
un tipo de entrada en particular.

El presupuesto de búsqueda se barrió en vez de adivinarse, sobre 256 KB de
texto repetitivo contra el nivel 9 de `ansimax` a 70,7 ms:

```
chain  nice   bytes   vs ansimax     time
 4096   258   22.317      -3,42%   1482 ms
 1024   192   22.337      -3,33%   1187 ms
  384   128   22.972      -0,58%    456 ms
  192    96   23.765      +2,85%    238 ms
   96    64   24.271      +5,04%    150 ms
   48    32   25.838     +11,82%     94 ms
```

Por debajo de unos 384 la ventaja de ratio desaparece y solo queda la
lentitud, que es el peor lugar de la curva. Así que el modo usa el
presupuesto completo: existe para gastar tiempo en bytes.

---

## Velocidad por nivel

```
                   nivel 1          nivel 6          nivel 9
                ansimax / ae     ansimax / ae     ansimax / ae
scanlines-48k    7.148 /   122    1.350 /   216    2.609 /   104
png-rows-192k    5.318 / 1.558    4.305 /   379    3.355 /   404
textish-256k     6.747 / 2.831   14.390 / 7.106   63.364 / 79.970
source-like      5.348 / 1.117    7.379 / 2.551   10.936 /  9.799
random-128k     10.179 / 2.665   10.788 / 3.697   10.749 /  2.910
```

Más rápido en todos lados salvo **nivel 9 en texto repetitivo**, donde
`ansimax` es 1,3x más veloz. Las cadenas de hash de 3 bytes sobre texto con
vocabulario chico se vuelven enormes —un trigrama puede repetirse cuarenta
mil veces— y recorrerlas es el costo. La cadena del nivel 9 es 1024 y no los
4096 de zlib porque 4096 midió *peor en los dos ejes*: 23.435 bytes en 98 ms
contra 23.389 en 84 ms de 1024. Un recorrido más largo encuentra
coincidencias más lejanas, y una coincidencia lejana gasta en su código de
distancia más bits de los que recupera en largo.

---

## Medido y descartado: package-merge

DEFLATE topa los códigos Huffman en 15 bits. zlib construye el árbol sin
límite y parcha los desbordes, que es una heurística. Este crate implementa
**package-merge** (Larmore y Hirschberg), que es *óptimo* bajo el tope: una
solución al problema del coleccionista de monedas, variante boundary, O(nL)
en tiempo y O(n) en espacio.

Valió **0 bytes**.

En los corpus de arriba, el tope de 15 bits se activa en **0 de 6 alfabetos**
y el código sin límite más profundo mide **14 bits**. Cuando el tope no se
activa, el problema con restricción y el problema sin restricción son el
mismo problema: Huffman plano ya lo resuelve de forma óptima y package-merge
devuelve el código idéntico. Para que el tope muerda hacen falta frecuencias
tipo Fibonacci, donde cada peso es la suma de los dos de abajo.

Así que la construcción se quedó y cambió el orden: Huffman plano de dos
colas primero, package-merge solo cuando el tope realmente se activa. Eso
llevó la construcción de códigos de **46 µs a 5,8 µs** por alfabeto de 288
símbolos sin cambiar un solo byte de salida, y mantuvo la garantía para la
entrada que la necesita.

El test que lo mide imprime los dos números en cada corrida, así que la
afirmación queda verificada y no recordada.

---

---

## QR, y el palette que no pudo seguirlo

`encodeQR` es byte-exacto con `ansimax`: **1.152 símbolos, 2.160.288 módulos,
cero diferencias**, en los cuatro niveles, todas las máscaras y las versiones
1 a 40.

Esa exactitud es estructural, no cuidadosa. La selección de modo,
Reed-Solomon sobre GF(256), el entrelazado de bloques, la colocación de
módulos, el enmascarado y el scoring de penalidad son todos aritmética entera
sobre una grilla. No hay punto flotante en ningún lado, así que no hay nada
que dos implementaciones puedan redondear distinto.

```
encodeQR           ansimax    ae-core     gana
encode-url          172 µs      90 µs    1,90x
encode-v10        1.459 µs     785 µs    1,86x
encode-numeric    1.089 µs     619 µs    1,76x
encode-H-long     1.587 µs     889 µs    1,79x
```

Modesto al lado de los números de compresión, y por una razón que vale
nombrar: QR es búsquedas en tabla y manipulación de bits, cosa que
JavaScript hace perfectamente bien. El encoder de `ansimax` ya está ajustado
— la mayor parte de la ganancia restante salió de copiarle una idea suya, el
**scoring de penalidad acotado**: elegir una máscara solo necesita saber cuál
de las ocho es la más chica, así que una candidata se abandona apenas su
puntaje parcial supera al mejor. Eso llevó de 1,56x a 1,86x.

La primera implementación de penalidad acá buscaba un patrón fijo de siete
módulos y eligió una máscara distinta a la de `ansimax` en el primer símbolo.
La regla 3 del estándar es una **proporción**, 1:1:3:1:1 con cuatro módulos
claros a un lado, así que hay que puntuarla por longitudes de racha. El gate
de paridad lo cazó de inmediato, que es el argumento para comparar la grilla
entera y no un hash de ella.

### medianCut: medido, y no intentado

`medianCutPalette` es el número más grande del benchmark —**3.171 µs**— y no
está en este crate. Parte cajas de color en **Oklab**, y Oklab pasa por una
raíz cúbica.

`f64::cbrt` en Rust y `Math.cbrt` en V8 **difieren en el último ULP en 330 de
4.097 muestras** en el rango que Oklab les da. Lo probé antes de escribir una
línea del port, que es la única razón por la que no está a medio escribir
ahora. Una diferencia de un ULP mueve el borde de una caja, un borde movido
cambia una partición, y una partición cambiada cambia el palette — así que un
port fiel no podría ser byte-exacto sin reimplementar la raíz cúbica de V8
exactamente, que es frágil de la manera que deja de ser graciosa cuando V8 la
cambia.

Las opciones honestas son un palette distinto al de `ansimax`, o un `cbrt`
bit-exacto de la libm de otro. Ninguna vale 3 ms hoy, así que la medición
queda escrita y la función se queda en TypeScript.

---

## Bugs que esto encontró, y cómo

Todos salieron de una medición, no de leer el código.

- **Inflar bloques *stored* byte por byte** a través del lector de bits: 9x
  más lento que el TypeScript que reemplaza, justo en la entrada que es
  *toda* bloques stored. Copiar el tramo en bloque lo arregló.
- **`good_length` aplicado dentro del bucle** de búsqueda en vez de una vez
  antes, y contra el mejor actual en vez de la coincidencia anterior.
  Re-clampeaba en cada candidato y destripaba la búsqueda: 18% del ratio en
  nivel 4.
- **Lazy matching sin tope `max_lazy`**, reteniendo toda coincidencia en vez
  de solo las cortas: 12% peor en nivel 4 que en nivel 3, con los diales
  leyéndose como si estuvieran al revés.
- **Un self-loop en la cadena de hash** por insertar una posición dos veces,
  que dejaba `prev[at] = at` y truncaba la cadena en silencio.
- **Un fixture de bloque stored con `len as u16`**, que truncaba 262144 a 0 y
  medía un stream vacío a "9242 GiB/s". Un throughput así de bueno es un
  reporte de bug.
- **Una expectativa de Adler-32 escrita a mano** que estaba mal; solo zlib,
  como oráculo externo, podía decirlo.

---

## Saber qué implementación te tocó

Que falte el paquete de tu plataforma es silencioso a propósito: corre el
fallback en TypeScript puro y tu programa sigue andando. Es el default
correcto en runtime y el equivocado en un benchmark, así que el motor dice
cuál está vivo.

```ts
import { engineStatus } from 'ansimax-engine';

engineStatus();
// → { native: true, accelerated: ['base64Encode', 'base64Decode'] }

// Vale la pena afirmarlo en CI: un benchmark que midió el fallback sin
// avisar es un benchmark que miente a tu favor.
if (!engineStatus().native) throw new Error('native addon did not load');
```

---

## Cómo se ponen de acuerdo las dos mitades

Al Rust no se le cree porque se escribió con cuidado. Se le cree porque se
contrasta contra el TypeScript que reemplaza:

- **`npm run test:parity`** — 20.000 rondas de largos y patrones de bytes
  aleatorios, afirmando que la salida de Rust es byte-idéntica a la de
  `ansimax`. La última corrida cubrió 38.411.606 bytes con cero diferencias.
  Con semilla, así que una falla se reproduce desde su semilla y no queda en
  "pasó una vez en CI".
- **Vectores del RFC 4648** en los tests de Rust, para que una implementación
  no pueda estar consistentemente mal consigo misma — justo lo que un test de
  ida y vuelta no puede ver.
- **Tres implementaciones, una especificación.** El addon nativo, el fallback
  en TypeScript y el mock de los tests son código deliberadamente distinto.
  Coinciden solo si los tres implementan lo mismo.

La paridad corre en cada plataforma que publica un binario, como gate de
release.

---

## Estructura

```
crates/ae-core/     Rust puro, sin dependencias de terceros — la misma regla de ansimax
crates/ae-node/     la superficie N-API: convierte, llama a ae-core, convierte de vuelta
src/index.ts        la capa de ruteo y el fallback en TypeScript
bench/boundary.cjs  cuánto cuesta cruzar, y desde dónde conviene
__tests__/parity.cjs  identidad byte a byte contra la ansimax publicada
```

`ae-core` no tiene Node adentro ni crates de terceros, así que `cargo test`
corre los algoritmos solos. `ae-node` no tiene lógica: cualquier cosa que
decidiera sería imposible de testear sin un proceso de Node en el medio.

---

## Desarrollo

```bash
npm install
npm run build          # napi build + tsup
npm test               # cargo test + vitest + el chequeo dual del paquete
npm run bench:boundary # el piso y el cruce, en tu máquina
npm run bench:rust     # criterion, dentro de Rust, sin la frontera
```

El TypeScript se lintea con Biome y el Rust con `cargo fmt` más `clippy -D
warnings`; CI corre los tres.

`cargo bench` y `bench/boundary.cjs` responden preguntas distintas a
propósito. El primero dice si el Rust es rápido; el segundo dice si llegar
hasta él conviene. Un solo número que mezclara las dos cosas no podría
decirte qué mitad mejorar.

---

## Relación con ansimax

`ansimax` es la librería. Esto es la misma librería con un motor más rápido
debajo de las partes que se benefician, y depende de `ansimax` en vez de
forkearla — así la API no puede derivar, y un arreglo allá llega acá en el
siguiente install.

Usá `ansimax` cuando no quieras dependencias nativas. Usá `ansimax-engine`
cuando estés codificando imágenes, comprimiendo o generando códigos en un
loop y los microsegundos aparezcan en un profile.

---

## Licencia

Apache-2.0. Ver [LICENSE](LICENSE) y [NOTICE](NOTICE).
