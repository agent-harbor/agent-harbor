<!-- cspell:disable -->

# VA-P6 recording sheet

For the operator. The household records itself on the endpoint phone that will hear the game,
in sessions the operator starts. Agents record nothing and play nothing. A child records only
with the operator's explicit consent, and the child's takes stay on the operator's devices.

## Files

16 kHz mono 16-bit WAV, in one folder per speaker. Name the folders with labels such as `adult1`,
`adult2`, `child1`, never real names. If the phone records m4a, convert each file with
`ffmpeg -i in.m4a -ac 1 -ar 16000 -c:a pcm_s16le out.wav`.

| File                    | What                                                     |
| ----------------------- | -------------------------------------------------------- |
| `enroll-00.wav` … `-02` | the three passages below, one per file (about 10 s each) |
| `calib-00.wav` … `-04`  | the say-it phrase, five times, one per file              |
| `test-00-near.wav` …    | test phrases 0–9, about 1 m from the phone               |
| `test-10-far.wav` …     | test phrases 10–19, from across the room                 |
| `tv/test-NN-far.wav`    | 40 short stretches (2–4 s) of television or radio speech |

Record the enrollment and say-it takes in one session, and the test takes in a later session,
on another day if possible. A voice is never as steady as it was at enrollment, and the test
should show that.

## Enrollment passages

1. Днес времето е хубаво и след обяд ще излезем на разходка в парка до реката, където децата
   обичат да хранят патиците и да тичат по тревата.
2. В неделя сутрин приготвяме палачинки, слагаме масата на балкона и слушаме радио, докато
   навън минават колите и съседите поливат цветята си.
3. Книгата, която четем вечер, разказва за малко мече, което се загубило в гората и намерило
   пътя към дома с помощта на една мъдра стара сова.

## Say-it phrase

Започваме играта на пансион.

## Test phrases

0. Хайде, започваме играта.
1. Почваме пансион, всички на килимчето.
2. Време е за пансион.
3. Пусни музиката, моля.
4. Стоп, спри за малко.
5. Колко е часът сега?
6. Искам да чуя приказка.
7. Да играем на училище.
8. Кажи ми гатанка.
9. Продължаваме оттам, докъдето стигнахме.
10. Нека да броим до десет.
11. Още една игра, моля.
12. Сядайте, започваме урока.
13. Тихо, всички слушат.
14. Кой е наред сега?
15. Добре, край на играта.
16. Направи го по-силно.
17. Запиши, че днес бяхме много добри.
18. Какво ще правим утре?
19. Лека нощ, до утре.
