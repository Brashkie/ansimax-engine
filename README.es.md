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
| `base64Encode` | Rust, AVX2 donde la CPU lo tenga | byte-idéntico |
| `base64Decode` | Rust | nuevo — `ansimax` no tiene decoder |
| `crc32` | Rust, folding con `pclmulqdq` | byte-idéntico |
| `adler32` | Rust, AVX2 donde la CPU lo tenga | byte-idéntico |
| `adler32` | Rust | byte-idéntico |
| `inflate`, `inflateRaw` | Rust | byte-idénticos (inflar es determinista) |
| `deflate`, `deflateRaw` | Rust | válido, no byte-idéntico — ver abajo |
| `encodeQR` | Rust, búsqueda de máscara empaquetada | byte-idéntico, cada módulo |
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

---

## base64, y la única línea de ensamblador

Muła–Lemire, 24 bytes de entrada y 32 de salida por iteración, con AVX2
donde la CPU lo tenga.

```
base64Encode     ansimax TS    ae-core     mejora     GB/s
1 KB                 8,9 us     0,11 us      81x     9,24
48 KB              444,3 us     3,84 us     117x    12,81
1 MB            80.124,3 us    85,19 us     940x    12,31
```

La fila de 1 MB lo favorece: el encoder de `ansimax` se degrada feo a ese
tamaño, así que casi todo ese 940x es degradación suya y no velocidad de
este paquete. Contra **el encoder escalar de este mismo paquete** — que
sigue siendo el camino de reserva y sigue en los tests — la ruta vectorial
es **7,65x**, y ese es el número que el trabajo realmente compró.

### Por qué hay ensamblador acá adentro

La parte interesante del algoritmo es cómo parte un grupo de 24 bits en
cuatro campos de 6. Eso pide desplazamientos de 18, 12, 6 y 0 — cuatro
cantidades distintas, que ninguna unidad SIMD hace en una instrucción. Así
que los campos se mueven con una *multiplicación*: multiplicar alto por
0x0400 es desplazar 6 a la derecha y por 0x0040 es desplazar 10, en la
misma instrucción sobre carriles alternos de 16 bits.

LLVM lo deshace. Reconoce que multiplicar alto por una potencia de dos es un
desplazamiento, reescribe la multiplicación como desplazamiento variable,
descubre que AVX2 tampoco tiene desplazamiento variable de 16 bits —
`vpsrlvw` es AVX-512 — y entonces ensancha a carriles de 32 bits con
`vpmovzxwd`, desplaza con `vpsrlvd` y vuelve a angostar. El ensamblado de la
versión con intrínsecos **no contiene ni un `vpmulhuw`**.

```
rust avx2 intrínsecos    7,31    8,86    8,70    6,00
rust avx2 + asm mulhi    9,66   12,50   11,91    6,42
c    avx2 intrínsecos    9,84   11,94   11,55    6,33
```

Un solo `asm!("vpmulhuw …")` lo recupera entero y aterriza sobre lo que C
consigue con el intrínseco normal. Es el único ensamblador de este crate, y
no está para ganarle al compilador en planificación — está para
**impedirle deshacer el algoritmo**.

### El camino de reserva también mejoró

El encoder escalar agregaba cuatro bytes de a uno por grupo. Uno solo de
cuatro bytes es **55% más rápido**: 1,08 → 1,67 GB/s. Eso no es pulido — es
el camino que corre una máquina sin AVX2, y además estaba favoreciendo en
silencio a la primera medición de la ruta vectorial, que daba 13,2x contra
el baseline lento y 7,65x contra el arreglado.

---

## adler32, y la mitad a la que el SIMD portable no llega

`adler32` corre en cada `deflate` y cada `inflate` con envoltorio zlib, y eso
lo hizo lo primero que valía la pena vectorizar: trabaja en cada flujo, lo
haya pedido alguien por su nombre o no.

```
adler32          ansimax TS    ae-core     mejora     GB/s
1 KB                 0,9 us     0,02 us     43,0x    49,04
48 KB               34,9 us     0,98 us     35,5x    49,92
1 MB               761,5 us    23,87 us     31,9x    43,93
```

Contra el bucle escalar de este mismo paquete — que sigue siendo el camino
de reserva y sigue en el bench — la ruta vectorial es **13,4x**.

Dos instrucciones lo sostienen, y las dos son de las que ningún tipo
vectorial portable puede nombrar. `_mm256_sad_epu8` contra cero suma 32
bytes en cuatro carriles de 64 bits de un solo paso; eso es una suma
*horizontal*, y la aritmética carril a carril no la puede expresar con
ningún ancho de registro. `_mm256_maddubs_epi16` contra los pesos
descendentes hace la parte posicional, multiplicando y sumando pares
adyacentes a la vez.

El término de distancia tampoco necesita un escalar corriendo. Un segundo
acumulador suma el primero una vez por chunk, así que cada chunk termina
sumando la suma de todos los anteriores exactamente una vez más — que es el
término `32·(M−1−k)` escrito como una suma por iteración en vez de una
multiplicación.

### Lo que habría costado el SIMD portable

El mismo kernel escrito en Zig solo con `@Vector` — sin intrínsecos, sin
ensamblador, y compilando para ARM sin tocarlo — medido sobre los mismos
datos:

```
                      1 KB     48 KB      1 MB     16 MB
escalar               2,76      2,76      2,73      2,61
@Vector portable     15,56     18,25     17,71     12,80
intrínsecos avx2     40,60     39,00     32,80     17,04
```

**El portable llega a la mitad.** Por sí solo es 6,6x sobre el escalar, así
que el trato es real donde no se puede pagar una segunda implementación: un
port a ARM lo tomaría antes que escribir NEON a mano. En x86, donde los
intrínsecos ya están escritos, la mitad no es un trato que convenga.

Ese número además es una corrección. Una corrida anterior de la misma
comparación ponía al portable en un *sexto* de los intrínsecos, y eso era
una bandera de compilación, no un hecho: la mitad de Zig se estaba
compilando en el baseline del target, que es SSE2 — 128 bits contra 256, y
sin `pshufb` siquiera. Contar instrucciones con codificación VEX en el
ensamblado emitido lo encontró, y el arreglo fue compilar la mitad vectorial
por separado con AVX2 habilitado, porque Zig elige su CPU por compilación
donde Rust y C la eligen por función.

---

## crc32 pliega en vez de buscar en tabla

La tabla nunca fue el camino rápido, fue el portable. `crc32` ahora
multiplica sin acarreo con `pclmulqdq` donde la CPU lo tiene, plegando el
mensaje como polinomios sobre GF(2)[x] en lugar de recorrer 16 KiB de tabla.

```
crc32            ansimax TS    ae-core      gana     GB/s
1 KB                 2,2 µs     0,3 µs      7,8x     3,57
48 KB              108,7 µs     3,2 µs     33,9x    15,33
1 MB             2.712,3 µs    38,6 µs     70,4x    27,20
```

Contra la implementación anterior de este mismo paquete —slicing-by-16, que
sigue siendo el respaldo— el folding gana **7,7x**. El shootout que lo
decidió:

```
                      1 KB     48 KB      1 MB     16 MB
byte a byte           0,50      0,49      0,49      0,49
slice-by-16           3,13      3,09      3,09      2,91
folding, una cadena   6,07      6,46      6,46      6,01
folding, cuatro      15,20     24,08     24,33     14,98
```

**Cuatro acumuladores en vez de uno, y ahí está casi todo el número.** Mismo
algoritmo y la misma cantidad de multiplicaciones; lo único distinto es que
las cuatro cadenas son independientes. `pclmulqdq` tarda varios ciclos en
dar su resultado y acepta una operación nueva cada ciclo, así que una sola
cadena deja la unidad parada. Es la misma razón por la que slice-by-16 le
gana al byte a byte, un nivel más abajo.

En 16 MB todo lo rápido converge alrededor de 15 GB/s porque el buffer ya no
entra en caché y el cuello es el bus de memoria, no el código. Fijate que
slice-by-16 casi no se mueve ahí: nunca estuvo cerca del techo. El folding
sí.

### Derivadas, no copiadas

Las cinco constantes de folding se calculan en tiempo de compilación desde
el polinomio por multiplicación repetida, y los tests las contrastan contra
las que publican zlib-ng y Chromium. Una derivación que coincide con una
fuente independiente vale más que una fuente copiada dos veces.

Cuál mitad del acumulador lleva cuál constante se resolvió igual. Invertirlo
igual produce un checksum de apariencia razonable, así que en vez de
recordarlo se corrieron los dos órdenes contra la implementación de tabla y
se dejó el que coincidía.

### Dos formas de ir lento, así que dos cosas reportadas

Una CPU sin multiplicación sin acarreo toma el camino de tabla y da el
resultado correcto. Eso está bien en runtime y es justo lo que un benchmark
no debería ignorar, así que `engineStatus()` lo dice:

```ts
engineStatus();
// → { native: true, accelerated: [...], crc32Backend: 'pclmulqdq' }
```

Los dos caminos están obligados a dar salida byte-idéntica en **todos los
largos de 0 a 4096** más la continuación con semilla, en `cargo test`, y
contra `ansimax` en los tamaños donde la implementación cambia, en el gate
de paridad. Una suite de fixtures cortos pasaría sin ejecutar nunca el
código que se publica.

### Lo que vale, honestamente

Dentro de `png/encode`, el crc32 de 48 KB de scanlines baja de unos 15 µs a
2 µs sobre un total de 1.599 µs — **menos del 1%, ruido**. El 70x es para
quien llama `crc32` directo sobre buffers grandes, que es un uso real y está
en la API pública, pero no mueve la codificación de PNG.

### La pregunta del lenguaje, medida

Los mismos dos kernels, escritos en C con el mismo algoritmo y las mismas
constantes, compilados por el mismo LLVM:

```
                           1 KB    48 KB     1 MB
C gana en folding         +0,6%    +6,6%    +4,8%
Rust gana en tablas      +11,4%   +12,7%   +12,0%
folding sobre tablas       4,8x     7,9x     7,8x
```

Cada lenguaje gana un kernel, y el algoritmo gana por dos órdenes de
magnitud más que cualquiera de los dos. Un 3–6% no paga una segunda cadena
de build, un segundo compilador en siete targets de CI, y un segundo lugar
donde la verificación byte-exacta se puede escapar. Así que: un solo
toolchain.

Dos explicaciones del 12% de Rust en el kernel de tablas se probaron y las
dos estaban equivocadas — `restrict` en los punteros de C no cambió nada, y
emparejar el nivel de optimización en `-O3` tampoco. Es consistente en los
cuatro tamaños, lo que descarta cualquier cosa que pase una vez por llamada
y deja solo el cuerpo del bucle. Sin explicar, y anotado como sin explicar.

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

## La búsqueda de máscara de QR, sobre filas empaquetadas

Un encode de QR es **5,5x más rápido**. El 96% de uno era la búsqueda de
máscara — ocho máscaras, cada una aplicada a la grilla entera y puntuada
contra cuatro reglas de penalización — y se desarmó en cinco pasos, cada uno
medido antes de escribir el siguiente.

```
cinco tamaños de payload sumados     level L     level H
antes                               3473,27 us  7787,14 us
regla 2 empaquetada                 2835,94     6182,24
reglas 1 y 3 sin ramas              2100,51     4780,08
índice ring en vez de un shift      1618,60     3478,77
transpuesta de matriz de bits       1339,72     2794,02
sin enmascarar la grilla nunca       622,85     1411,66
```

### Regla 2: 64 bloques por vez

La regla 2 pregunta si cada bloque de 2x2 es de un solo color — cuatro cargas
y tres comparaciones por bloque. Empaquetada en palabras de 64 bits son tres
XOR, dos AND y un popcount por **64** bloques:

```text
~(a ^ a>>1)   la columna x coincide con x+1 en la fila y
~(a ^ b)      la fila y coincide con la y+1 en la columna x
~(b ^ b>>1)   la columna x coincide con x+1 en la fila y+1
```

De 1080 µs a 48 sobre las ocho máscaras, **22,5x**. El empaquetado es
`vpcmpgtb` más `vpmovmskb` donde la CPU tenga AVX2 — 32 módulos por par de
instrucciones, porque `bool` ya es un byte que vale 0 o 1.

### Reglas 1 y 3: recorrer rachas, no módulos

Recorrían cada módulo preguntando "¿del mismo color que el anterior?", que
sobre una grilla de QR no es una rama predecible: unos 6,3 ns por módulo para
un bucle que no hace casi nada, que es más o menos un fallo de predicción.
`w ^ (w >> 1)` lo contesta para 64 módulos de una, y `trailing_zeros` recorre
después las *rachas* — alrededor de la mitad de iteraciones, ninguna
ramificando sobre los datos.

Cómo se *puntúan* las rachas no se tocó. La misma máquina de estados se
levantó intacta, así que un desacuerdo con el bucle viejo solo podía venir de
la extracción, y el test podía decir cuál de las dos mitades estaba mal.

### El historial de rachas era el costo real

Mantenía sus siete largos con el más nuevo primero desplazando el arreglo en
cada racha: un movimiento de 24 bytes por racha, y las rachas llegan una cada
dos módulos. Un índice rotante en su lugar valió **23-27% del encode entero**
por sí solo — más que la regla 2 y la reescritura sin ramas juntas.

### Y entonces el cuello pasó a ser la transpuesta

Las reglas 1 y 3 leen columnas como filas, y eso necesita la grilla
transpuesta. Era un bucle módulo por módulo, y una vez que las reglas
salieron baratas pasó a ser la pieza más cara de la búsqueda: 648 µs contra
34 de empaquetar las filas. Como transpuesta de matriz de bits de 64x64
—seis rondas de desplazar, enmascarar y xor por bloque, nueve bloques para el
símbolo común más grande— son 51 µs. **12,6x.**

Los desplazamientos van espejados respecto de la forma que da *Hacker's
Delight*. El libro numera las columnas desde el bit más significativo; este
empaquetado las numera desde el menos, que es la dirección natural cuando la
columna `x` es el bit `x % 64`. Escrito como el libro produjo una rotación —
una respuesta plausible y equivocada, no algo que se vea roto.

### No es por localidad

Esa fue la primera suposición y estaba equivocada. La grilla del símbolo más
grande son 31 KB de `bool` y ya está en caché; medido, el recorrido por
columnas de las reglas 1 y 3 — que salta 149 bytes entre lecturas — era *más
rápido* que el recorrido por filas. No había nada que acercar. El
empaquetado compra aritmética.

### Cómo se lo ata a la respuesta vieja

Las dos implementaciones módulo por módulo se quedan en el árbol bajo
`cfg(test)`, así que las nuevas se comparan contra algo que no son ellas
mismas: 160 grillas reales, los cuatro niveles de corrección en cinco tamaños
de payload bajo las ocho máscaras, que es lo que pone el borde de palabra de
64 bits en un offset distinto contra cada ancho de QR. La transpuesta tiene su
propio test contra leer la grilla por columnas, porque una transpuesta es lo
más fácil de equivocar sutilmente acá y seguiría dando un puntaje plausible.

`qr-parity.cjs` después ata el codificador entero a `ansimax` sobre 1152
símbolos y 2.160.288 módulos.

### Ninguna candidata se escribe nunca en la grilla

Ese fue el último paso y el más grande. Una máscara es función de la
posición, no de los datos, así que lo que cambia es el mismo XOR siempre — y
los bits de formato, que la máscara nunca toca, son la única otra diferencia
entre una candidata y la siguiente. Así que la grilla se empaqueta una vez
con el formato de la máscara 0 escrito, y cada candidata está a un XOR de
distancia. Transponer es lineal sobre XOR, así que la vista por columnas sale
igual.

Eso sacó dos pasadas completas por cada módulo por candidata *y* el
re-empaquetado, y valió otro **2,1x** encima de todo lo anterior.

El patrón se genera como palabras y no módulo por módulo. Las ocho funciones
de máscara dependen de `x` solo a través de `x % 2`, `x % 3` y `(x / 3) % 2`,
así que para una fila fija se repite con período seis: seis evaluaciones dan
el patrón de la fila y una multiplicación lo replica a lo ancho de una
palabra de 64 bits.

Rotar la palabra ya armada para desfasarla es lo obvio y está mal, porque 64
no es múltiplo de seis — los bits que dan la vuelta por arriba caen
desfasados. El patrón de seis bits se rota *antes* de replicarse. El test lo
agarró en la décima fila de un símbolo de 129 módulos, que es la primera fila
en la que los bits de formato dejan de taparlo.

### Lo que queda

Nada evidente. La búsqueda es ahora los dos recorridos de rachas y poco más.

## Dónde se va de verdad el tiempo de un encode de QR

El 96% es la búsqueda de máscara.

```
                   buscando   máscara fija   la búsqueda es
level L, 2048 B   2009,1 us        77,8 us           96,1%
level H, 2048 B   4654,4 us       146,8 us           96,8%
```

Ocho máscaras, cada una aplicada a la grilla entera y puntuada contra cuatro
reglas de penalización. El empaquetado de bits, Reed-Solomon y la
construcción de la grilla se reparten el 4% restante.

Ese número está medido forzando una máscara por la opción pública, que es un
camino soportado y no un borrado. La distinción importa, porque el primer
intento acá fue un borrado y mintió: anular el bucle interno de Reed-Solomon
lo ponía en el 55% de un encode a level H. Ese bucle es lo único que escribe
el registro del resto, así que sacarlo deja al compilador plegar también el
término de realimentación y el desplazamiento por byte — la medición cubría
la función, no el bucle. Medida como corresponde, la función es menos del 1%
de un encode.

El bucle interno de Reed-Solomon sí mejoró 10-27% en sus propios términos,
tomando el logaritmo de cada coeficiente del generador una vez por encode en
lugar de una vez por byte de datos. Se queda por ser estrictamente más
rápido y hoy vale cerca del 0,2% de un encode. Si alguna vez se arregla la
búsqueda de máscara, pasa a ser un quinto del trabajo.

---

## Medido y descartado: el refill sin ramas del lector de bits

El lector de bits de inflate se rellena de a un byte. La versión rápida
estándar carga ocho de una y no tiene ramas — una carga y tres operaciones
aritméticas contra un bucle que corre hasta ocho veces. Sobre un lector de
bits medido *aislado*, sin nada más corriendo que una dependencia serial de
anchos, es **2,2x**.

Dentro de este decodificador no vale nada:

```
                   texto (us)                ruido (us)
ocho bytes     784,3  775,3  788,4     44,7  40,2  42,4
byte a byte    785,6  776,4  778,5     41,8  38,7  40,6
```

Idéntico sobre entrada comprimible y un poco peor sobre incomprimible.
inflate pasa su tiempo en la tabla de Huffman y en la copia LZ77; el refill
es una fracción lo bastante chica como para que la rama extra cueste más
que el bucle que saca.

El kernel aislado no estaba mal, estaba contestando otra pregunta — igual
que pasó con GF(256). Un búfer multiplicado por un coeficiente fijo es 21x
más rápido con `pshufb`, y Reed-Solomon multiplica un arreglo *corto* por un
coeficiente que cambia en cada byte, así que armar las tablas cuesta más que
el trabajo. Dos de los cuatro kernels de ese shootout no transfirieron.
Medir el kernel no es medir el programa.

Además traía un bug que vale anotar. El refill de ocho bytes deja los bits
del byte en el cursor que no entraron bajo el bit 64 por encima de la cuenta
de bits válidos — sano por sí solo, porque el próximo refill recarga el
mismo byte y hace OR de bits idénticos encima. Pero `read_bytes` drena el
buffer y después copia directo del origen, saltando el cursor por encima de
esos bytes y dejando los bits viejos para que choquen con el refill
siguiente. Dio `BadCode` en un round trip de 1 MB, y ningún test unitario lo
atrapó: la batería se había corrido filtrada a `inflate` después de un
cambio que afecta al decodificador entero.

El razonamiento queda al lado de `refill` para que no se vuelva a planificar.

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
