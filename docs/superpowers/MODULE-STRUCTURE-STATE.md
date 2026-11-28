# Состояние: модульная структура по стандарту (незакоммичено)

Ветка `feature/rill-lang-haskell2010-conformance`, база `2dab39d`.
Сборка: **0 ошибок**. Гейт: **Running=56 == results=56** (полнота держится).
Уникальных падающих тестов: **88** (базовая линия была 21).

## Сделано

### 1. `Expr::Ref` несёт владельца
`Ref(String, Span)` → `Ref(String, Option<ModuleId>, Span)`.
`None` = обычное имя; `Some(m)` = квалифицированное (тело, вставленное из `m`).

Квалификация ставится **при регистрации модуля** (`import_module`), а не на сайтах
инлайна: `qualify_decl` для обычных определений, `qualify_body` для instance-тел и
class-defaults.

### 2. `__`-резервация удалена как механизм защиты
`resolve` больше не отвечает на `__`-имена из `Compiler`; защита — §5.5.2.

### 3. `import` реализован (§5.3)
- `ImportDecl` → `ModuleInfo::imports` (раньше парсился и выбрасывался);
- `import Nope` → ошибка (раньше молча компилировалось);
- `ImportSpec` (`hiding`, списки, `T(..)`) применяется в `resolve` (`import_allows`);
- §5.6.1: явный `import Prelude (…)` подавляет автоматический.

### 4. Этажи модулей
```
RLC.unlifted    Int# Char# Double# ByteArray#        imports=[]
Compiler        252 имени: Int Integer … + 60 __ + tuples + storage-примитивы
                imports=[RLC.unlifted]
Data.Array      19 собственных + 9 реэкспорт         imports=[prelude, Compiler]
prelude         109 имён (Ix-инстансы вернулись сюда) imports=[Compiler]
foreign-catalog 33 FFI-описания                      imports=[prelude, Compiler]
```

### 5. `Data.Array` (Haskell 2010 Part II, гл. 14)
Интерфейс массива ВЫНЕСЕН из `PRELUDE` (206 строк → `DATA_ARRAY`):
`array`, `(!)`, `bounds`, `elems`, `listArray`, `accumArray`, `ixmap`, `update`,
`accum`, `assocs`, `indices`, STArray-обёртки.

Реэкспорт — **явный список 9 примитивов**, которые текст реально называет
(`arrayBounds`, `arrayFromList`, `arrayElems`, `arrayIndexFlat`, `arrayUpdate`,
`arrayAccum`, `arrayFromAssocs`, `arraySeed`, `arrayFromListChecked`).
**60 `__`-примитивов НЕ утекают** (первая версия реэкспорта их пропускала).

Замерено:
```
import Data.Array + bounds (listArray …)   → OK
без import                                  → отказ
Data.Array exports 28, утечек __ : 0
```

### 6. Тестовая поверхность внутренняя
`compile_eval`/`test_eval` → `pub(crate)` + `cfg(any(test, feature="test-support"))`.
105 модулей перенесены `tests/` → `src/tests/`; 56 интеграционных остались.
`tests/common` разделён: crate-копия (полная) и integration-копия (только программы).
`ffi_extended` удалён — структурно невозможен (внешние крейты зависят от `rill-lang`,
а `ProgramRunner` требует `main :: IO ()`, так что буферный результат недостижим).

### 7. `main_decl()` → `decl_named(name)`
Был захардкожен `"main"` (41 вызов) + 13 инлайновых `find` → **51 вызов одного метода**.

### 8. `implicit_imports` разделён по ролям
- `compiler_modules()` — реестр: какие модули есть и что от чего зависит;
- `implicit_imports(mode)` — §5.6.1 (`prelude`/`lazy-prelude`) + **задокументированное
  расширение rill**: `foreign-catalog` (FFI-каталог, вне Haskell 2010).

### 9. Единственная дверь поиска объявлений
Удалены `decl_of`, `decl_of_at`, `decl_of_at_cloned`, `decl_of_cloned`,
`decl_of_qualified` как отдельные двери — остался `lookup(name, owner)`.

## Осталось (88 падений)

### A. Тесты без `import Data.Array` (главное)
11 модулей в `src/tests/` + 2 интеграционных (`bang_vs_index`, `ref_is_a_handle`).
Хелпер `common::eval_importing(imports, decls, expr)` готов, но применён частично:
13 файлов уже правлены, но **regex по строковым литералам трижды портил файлы** —
дальше править вручную, по одному.

`bang_vs_index.rs` восстановлен из git HEAD (чистый).

### B. Буферный мост — раскладка не решена
```
bufferFromDouble   declared by Compiler   named by no text
bufferFromArray    declared by Compiler   named by no text
arrayFromBuffer    declared by Compiler   named by no text
```
Это `Decl::Builtin` в `Compiler`, но их **никто не реэкспортирует** и текст
`Data.Array` их не называет → программа их не видит. Нужно решить: часть ли это
`Data.Array` (тогда текстовое объявление) или отдельный модуль.

### C. ST-примитивы — только `NameKind::Signature`, без `Decl::Builtin`
`newArrayFlat`, `getBounds`, `readArrayFlat`, `writeArrayFlat`, `modifyArrayFlat`.
`Data.Array`'s текст их вызывает и **компилируется**, но объявлений нет — при
использовании из программы они недостижимы.

### D. `PRELUDE_REEXPORTS` — остаётся константой
Должно стать `module PreludeList` в заголовке, но `exports: Option<Vec<String>>`
не умеет `module X`. Требует `ExportItem` (§5.2 формы 2–5).

## Открытые дефекты, найденные и НЕ исправленные

1. **`main x = x` и `main :: Double` в `Main` компилируются** — контракт §5.1
   применяется в `infer` только при `params.is_empty()` и отменяется написанной
   подписью. `ProgramRunner` ловит (`must have type IO t`), но `infer` — нет.
2. **`PRELUDE` без заголовка назван `prelude`** — §5.1 говорит: файл без заголовка
   это `Main`. Один и тот же текст получает два имени в зависимости от загрузчика.
3. **`PRELUDE_REEXPORTS` заменяет `import`** в заголовке — предпосылка п. D.
4. **`Data.Int`, `Data.Ratio`, `Data.Ix`, `System.IO`** не выделены:
   `Ratio` в `prelude` (по гл. 22 — `Data.Ratio`),
   IO-операции (`atEnd`, `write`, `stdin`) в `Compiler` (по гл. 41 — `System.IO`).
   `Data.Int` (гл. 18) требует `Bits` и `Storable` — двух классов, которых нет.
