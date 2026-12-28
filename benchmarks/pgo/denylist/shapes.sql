-- DENYLIST, stored as column-blind skeletons (do not train on these shapes): the queries of
-- benchmarks/instructions/shapes.sql, which the README's figures come from. One line per distinct skeleton, as
-- `pgo/lint-training-overlap.sh --skeletons <file> | sort -u` prints them, and one hash per statement, as `--exact-hashes`
-- prints them, where <file> holds the queries without their set-up. Made anew with every change of shapes.sql.
-- pgo-lint: skeletons
I into I using ( select I , I , I from I where I < = @ ) on I = I and I = I when I and I < @ then delete when I then update set I = I + I when not I then insert values ( I , I , I ) ;
I materialized view I ;
I table I bigint , I text ;
create index I on lineitem ( lower ( I ) , ( I * I ) ) where I < > @ ;
create index I on orders ( I , I ) ;
create table I select I , I , sum ( I ) , max ( I ) from I group by @ , @ ;
delete from I using I where I = I and I in ( @ ) ;
delete from I where I % @ = @ ;
insert into I select * from I where I between @ and @ ;
insert into I select I , I , I from I where I < = @ ;
insert into I select I , I from I where I < = @ ;
insert into I select I , count ( * ) , sum ( I ) from I where I > = date @ group by @ on conflict ( I ) update set I = I + I , I = I + I ;
insert into k@ ( I , I , I ) select I , I , I from I where I < = @ ;
select * from I order by I desc , I , I limit @ ;
select * from I where I = date @ ;
select I % @ , count ( distinct I ) , count ( distinct I ) from I group by @ ;
select I , ( select count ( * ) from I where I < @ box ( point ( I * @ , I * @ ) , point ( I * @ + @ , I * @ + @ ) ) ) , ( select sum ( I ) from ( select round ( ( I < - > point ( I * @ + @ , @ ) ) : @ , @ ) from I order by I < - > point ( I * @ + @ , @ ) limit @ ) ) from generate_series ( @ ) ;
select I , I , I from I order by I , I , I offset @ ;
select I , I , I from I order by I desc , I , I , I offset @ ;
select I , I , I from I order by I desc , I desc , I limit @ ;
select I , I , count ( * ) , count ( distinct I ) from I group by @ , @ ;
select I , I , count ( * ) , max ( I ) from I group by I , I having count ( * ) > @ ;
select I , I , count ( * ) , round ( max ( I ) , @ ) from ( select I , ntile ( @ ) over ( partition by I order by I , I ) , I / sum ( I ) over ( partition by I ) from I where I > = date @ ) group by @ , @ ;
select I , I , count ( distinct I ) , sum ( I ) from I where I < date @ group by grouping sets ( ( I ) , ( I ) , ( ) ) ;
select I , I , extract ( @ from I ) , count ( * ) , sum ( I ) from I group by cube ( @ ) ;
select I , I , extract ( @ from I ) , count ( * ) , sum ( I ) from I group by rollup ( @ ) ;
select I , I , grouping ( I , I ) , count ( * ) , sum ( I ) from I join I on I = I join I on I = I group by rollup ( I , I ) ;
select I , I . * from generate_series ( @ ) cross join lateral ( select count ( * ) , sum ( I ) from I where I between make_date ( @ , I , @ ) and make_date ( @ , I , @ ) ) ;
select I , I . * from unnest ( I [ @ , @ , @ , @ , @ ] ) cross join lateral ( select I , ts_rank ( I , I ) : @ ( @ ) from I , to_tsquery ( @ , I | | @ ) where I @@ I order by I desc , I limit @ ) ;
select I , I from I order by I , I offset @ ;
select I , count ( * ) , sum ( I ) , count ( distinct I ) from I cross join json_table ( I , @ columns ( I text I @ , I numeric I @ , I text I @ ) ) where I < = @ group by @ ;
select I , count ( * ) , sum ( I ) , min ( I ) , max ( I ) , avg ( I ) , sum ( I ) from I group by I ;
select I , count ( * ) , sum ( I ) from ( select @ , I , I from I union all select @ , I , I from I union all select @ , I , null from I ) where I is null or I < date @ group by I ;
select I , count ( * ) , sum ( I ) from I join I on I = I where I > date @ group by @ ;
select I , count ( * ) , sum ( I ) from I where I between date @ and date @ group by @ ;
select I , count ( * ) filter ( where I = @ ) , count ( * ) filter ( where I = @ ) , sum ( I ) filter ( where I < date @ ) , bool_or ( I > @ ) from I group by I ;
select I , count ( * ) from I cross join lateral jsonb_array_elements_text ( I - > @ ) group by I having count ( * ) > @ ;
select I , count ( * ) from I cross join lateral string_to_table ( I , @ ) where I < = @ group by I having count ( * ) > @ ;
select I , mode ( ) within group ( order by I ) , mode ( ) within group ( order by substr ( I , @ , @ ) ) from I group by @ ;
select I , percentile_cont ( @ ) within group ( order by I ) from I group by @ ;
select I , percentile_disc ( I [ @ , @ , @ , @ ] ) within group ( order by I ) from I where I > = date @ group by @ ;
select I , round ( stddev ( I ) , @ ) , round ( var_pop ( I ) , @ ) , round ( corr ( I , I ) : @ , @ ) , round ( regr_slope ( I , I ) : @ , @ ) from I group by @ ;
select I - > > @ , I # > > @ , count ( * ) , sum ( ( I - > > @ ) : @ ) from I group by @ , @ ;
select collatz ( @ ) ;
select count ( * ) , count ( I ) , count ( I ) from ( select I , max ( I ) from I where I < date @ group by @ ) full join ( select I , min ( I ) from I where I > date @ group by @ ) on I = I ;
select count ( * ) , count ( I ) , sum ( I ) from ( select I , I from generate_series ( date @ , date @ , interval @ ) left join ( select I , count ( * ) from I where I = @ and I = @ group by @ ) on I = I ) ;
select count ( * ) , count ( I ) , sum ( I ) from I left join I on I = I and I > @ ;
select count ( * ) , max ( I ) from I where I between @ and @ ;
select count ( * ) , max ( age ( I , I ) ) , count ( * ) filter ( where daterange ( I , I , @ ) & & daterange ( I , I + @ ) ) from I where I + interval @ > timestamp @ ;
select count ( * ) , min ( I ) from I where I ilike @ or I ~ @ ;
select count ( * ) , min ( I ) from I where I like @ ;
select count ( * ) , sum ( I % @ ) , max ( I ) from generate_series ( @ ) where I % @ < > @ ;
select count ( * ) , sum ( I ) , max ( I ) from ( select I , I , count ( * ) , sum ( I ) from I group by grouping sets ( ( I ) , ( I ) , ( I , I ) ) ) ;
select count ( * ) , sum ( I ) , max ( I ) from ( select I , count ( * ) , sum ( I ) from I group by I ) ;
select count ( * ) , sum ( I ) , sum ( I ) from generate_series ( @ ) cross join lateral ( select count ( * ) , sum ( I ) from I where I in ( I , I * @ , I * @ , I * @ ) or ( I = I and I < @ ) ) ;
select count ( * ) , sum ( I ) , sum ( first ) from generate_series ( @ ) cross join lateral ( select count ( * ) , min ( I ) first from I where I @ > jsonb_build_object ( @ , jsonb_build_object ( @ | | lpad ( I : @ , @ , @ ) ) ) or I @ > jsonb_build_object ( @ , I * @ , @ , @ ) ) ;
select count ( * ) , sum ( I ) from ( ( select I from I except all select I from I where I = @ ) intersect all select I from I where I < @ ) ;
select count ( * ) , sum ( I ) from ( select ( select max ( I ) from I where I = I ) from I where I < = @ ) ;
select count ( * ) , sum ( I ) from ( select I , I , count ( * ) from I group by @ , @ ) ;
select count ( * ) , sum ( I ) from ( select I , count ( * ) from I cross join unnest ( I ) group by I ) ;
select count ( * ) , sum ( I ) from ( select I , percentile_disc ( @ ) within group ( order by I ) from I group by @ ) ;
select count ( * ) , sum ( I ) from ( select I , rank ( ) over ( partition by I order by I desc ) from I ) where I = @ ;
select count ( * ) , sum ( I ) from ( select I from I except select I from I where I > @ ) ;
select count ( * ) , sum ( I ) from ( select I from I order by I , I limit @ ) ;
select count ( * ) , sum ( I ) from ( select I from I union select I from I where I > @ union select I from I ) ;
select count ( * ) , sum ( I ) from ( select I from I where I < date @ intersect select I from I where I > date @ ) ;
select count ( * ) , sum ( I ) from ( select count ( * ) over ( partition by I ) from I ) ;
select count ( * ) , sum ( I ) from ( select distinct on ( I ) , I from I order by I , I desc , I ) ;
select count ( * ) , sum ( I ) from I cross join lateral ( select I from I where I = I order by I desc , I limit @ ) where I < = @ ;
select count ( * ) , sum ( I ) from I join I on I = I where I < > @ ;
select count ( * ) , sum ( I ) from I join I on I = I where I > = date @ and I = @ ;
select count ( * ) , sum ( I ) from I join I on I between I and I + @ and I < > I ;
select count ( * ) , sum ( I ) from I where I = any ( array ( select I from I where I = @ ) ) ;
select count ( * ) , sum ( I ) from I where I between @ and @ and I in ( @ ) ;
select count ( * ) , sum ( I ) from I where I between date @ and date @ ;
select count ( * ) , sum ( I ) from I where I not in ( select I from I where I = @ ) and I > = all ( select I * @ from I ) ;
select count ( * ) , sum ( I ) from I where exists ( select from I where I = I and I = @ ) and not exists ( select from I where I = I and I = @ ) ;
select count ( * ) , sum ( I ) from generate_series ( @ ) join I on I = I ;
select count ( * ) , sum ( I - I ) from I join I on I = I where I < = @ ;
select count ( * ) , sum ( cardinality ( I ) ) , max ( I [ @ ] ) from ( select I , array_agg ( I order by I , I ) from I where I < = @ group by @ ) ;
select count ( * ) , sum ( cardinality ( I ) ) from I where I & & array ( select I from I where I % @ = @ ) ;
select count ( * ) , sum ( length ( I : @ ) ) from ( select jsonb_agg ( jsonb_build_object ( @ , I , @ , I , @ , I ) order by I ) from I where I < = @ group by I ) ;
select count ( * ) , sum ( length ( replace ( upper ( I ) , @ , @ ) ) ) , max ( reverse ( left ( I , @ ) ) ) , count ( * ) filter ( where strpos ( I , @ ) > @ ) , min ( md@ ( I ) ) from I ;
select count ( * ) , sum ( next - I ) , min ( I - I ) from ( select I , lag ( I ) over I , lead ( I ) over I next from I window I ( partition by I order by I , I ) ) ;
select count ( * ) from I where ( I < @ and I > @ ) or ( I = @ and I = @ ) or I = @ or I = I ;
select count ( * ) from I where I > = date @ and exists ( select from I where I = I and I > I * @ ) ;
select count ( distinct I ) , count ( distinct I ) from I ;
select date_trunc ( @ , I ) , count ( * ) , sum ( I ) from I group by @ ;
select extract ( @ from I ) , I , count ( * ) , sum ( I ) from I group by @ , @ ;
select extract ( @ from I ) , extract ( @ from I ) , count ( * ) , sum ( I - I ) from I group by @ , @ ;
select grade ( I ) , count ( * ) from I where I < = @ group by @ ;
select max ( I ) , sum ( I ) from ( select sum ( I ) over ( partition by I order by I , I ) from I ) ;
select regexp_replace ( I , @ , @ ) , count ( * ) , min ( I ) from I group by @ ;
select round ( max ( I ) , @ ) , round ( sum ( I ) , @ ) from ( select avg ( I ) over ( partition by I order by I rows between @ preceding and @ following ) from I ) ;
select spent ( @ ) ;
select sum ( I * ( @ - I ) * ( @ + I ) - I * @ ) , max ( I / I ) , sum ( I % @ + I % @ ) from I ;
select sum ( I * I ) from I where I between @ and @ ;
select sum ( cardinality ( I ) ) , max ( I ) from ( select array ( select I from I where I = I order by @ ) from I where I < = @ ) ;
select sum ( price_after ( I , I ) ) from I ;
select to_char ( I , @ ) , count ( * ) , max ( I ) from I group by @ ;
select walk ( ) ;
update I set I = I + I , I = I from I where I = I and I > @ ;
with I ( delete from I where I < date @ returning * ) , I ( insert into I select * from I returning I ) select count ( * ) , sum ( I ) from I ;
with I ( select I , sum ( I ) , count ( * ) from I group by I ) select count ( * ) , sum ( I ) from I where I > ( select avg ( I ) * @ from I ) ;
with I ( select I , sum ( I * ( @ - I ) ) from I group by @ ) , I ( select I , sum ( I ) from I join I on I = I group by @ ) , I ( select I , sum ( I ) , count ( * ) from I join I on I = I group by @ ) select * from I ;
with I materialized ( select I , date_trunc ( @ , I ) , sum ( I ) from I group by @ , @ ) select I , count ( * ) , sum ( I - I ) from I join I on I = I and I = I + interval @ group by I ;
with recursive t ( I , I ) ( select @ , @ : @ union all select I + @ , ( I * @ + I ) % @ from I where I < @ ) select count ( * ) , sum ( I ) , max ( I ) from I ;
with recursive t ( I , I ) ( select I , @ from I where I < = @ union all select I , I + @ from I join I on I between I * @ and I * @ + @ where I * @ < = @ ) select I , count ( * ) , sum ( I ) from I group by I ;
-- pgo-lint: exact-sha256 009964c3f28ee99a63e46965b6b844ddf77ed996cc4c01facf98065311aaba69
-- pgo-lint: exact-sha256 020a2d410156b5344abd26e1bdbd17628505c36b439cab94f725430c0cdfa8b5
-- pgo-lint: exact-sha256 098d0e24df93b238b596962797b4f9a56349d005b50c8a22ca8be29c5116d1c1
-- pgo-lint: exact-sha256 0cca6affe70f2758dd160bd3b08d376c4f445db55dcb3e541c6c63a17d77165e
-- pgo-lint: exact-sha256 0f4e4f75ff912edbf2cfae2aa1510c6e7d9a1744a83db6ea07d0d62ee1e06c5d
-- pgo-lint: exact-sha256 12cb6d4d75ce8b7aa8418a8f1891980c8224b9d9d0ec696f40b5b8bf958bd917
-- pgo-lint: exact-sha256 12fde83088b6b8986e9646f9f4e6d91b6867dd747f7dc67c0ac65d9996e3830b
-- pgo-lint: exact-sha256 15688121d48d4bdf10b962641810a3cb43d8383e7db6a876d174f1ea8d947e50
-- pgo-lint: exact-sha256 1753ae645309e08582903e71a5d8c4db0ae345717560d95a109131b6188ebb4a
-- pgo-lint: exact-sha256 18c3b2eb12407c3c577d2ac13e4bfe2d76b0949dfa4150e30d0c426fe6701f62
-- pgo-lint: exact-sha256 197300ba093ec3f37f2ad70aa6ce9f2d92933bfbb3644e4ac5f5ac06e51f45e1
-- pgo-lint: exact-sha256 1c9b83a3695689af581fdb208d96a970381d27d73a4dcff2882077b88931ba09
-- pgo-lint: exact-sha256 1d5e3ee76879ddaa7ea7afdb3aee146696ddc2415fc17d141ae7818c992fc040
-- pgo-lint: exact-sha256 1e88415aae0a1e62596f48f61001248520d8583c81e2ac438699bc92dd3e72f2
-- pgo-lint: exact-sha256 1ee67424db41ba85fd818b4bd48440aa76326d82146a94ab4a7604ee45e33621
-- pgo-lint: exact-sha256 2218ff2221e8289ea3a4aed2f781ca0c0c0e492fc1d24aa616611996a9860fe4
-- pgo-lint: exact-sha256 2493f279db8246877ce2a56da9284ddce1eb399bf7c982a1ff0e1e569751ea21
-- pgo-lint: exact-sha256 24faa58903f8ec2732e027984c9790d08eed3abb976e0562ef606342570d497b
-- pgo-lint: exact-sha256 27f3669ca82b8477b5e6ccd36f32fc83eeb7419ec80bd47b6698b89ce3fe1095
-- pgo-lint: exact-sha256 29eaa6de5b4cd248d340caec8ab3aaf847c9e6a2bf5f8b09a271efe6d4588056
-- pgo-lint: exact-sha256 2a5cde0f7aab41b8d6e8895245726e6ad04978d3aab4fa0270a512e2152aa3f7
-- pgo-lint: exact-sha256 2e2f94f8ff491007719fee2ab40fd74614ca8d640aff47ac39c3313a50f3d22e
-- pgo-lint: exact-sha256 2e6778b52d9130f04ac10b50fae190f9df16ff6413beb40643123d9cd1d144e7
-- pgo-lint: exact-sha256 2e9d43d23561a22cb8b427dfaf6333deffc672ee05e9e54f520b4f2aed8a9757
-- pgo-lint: exact-sha256 335c188161495ab07a2d2773d62197027ca3cac867750a49b54d9a9e286c9a33
-- pgo-lint: exact-sha256 33ad491ca38242a44470ae38bc5df513f5903968dec21a11b013c749297e7444
-- pgo-lint: exact-sha256 34958cc6f9ebecec7fb130c789623ba19fee7e25987fa0ed0de4b9ef28cdd904
-- pgo-lint: exact-sha256 36e98ecab4bdae50253e578c18c920eb3b1f527f9601ccf64611e9baf61d8c5c
-- pgo-lint: exact-sha256 37aa5ea44b387049f9e3544cdee8017ff9a35acb8950f2caa0796c8f2142f077
-- pgo-lint: exact-sha256 3bc664700a0d40b4b3a2f9eeb5735fc2cafa809c42beb69fff8670273ac0de4c
-- pgo-lint: exact-sha256 3ca7f221dd0d06b7e5010ce4346f48363cf04f661b8af37ca9005a746c15f8e4
-- pgo-lint: exact-sha256 3f696fbc67cde7683be5110b58ece0a2f2940052e50faa6e198143f76f9946e7
-- pgo-lint: exact-sha256 3fc317af0e59d7df7e675156df270fb3ff4259610cd275d6220569b960ddd8d5
-- pgo-lint: exact-sha256 42c0da8c447dfa93a8eb36337c4d4dc1f3282781ac8649f25792490b98bd5868
-- pgo-lint: exact-sha256 46412d4e49839dade5d1a870320e0607e4a0dc4d7e6bc6b255dc04ba5beeadfe
-- pgo-lint: exact-sha256 47c194673bb74abe6d96ff91c88d53acba7bc233ee06065bf64700e1447fb892
-- pgo-lint: exact-sha256 48543de6e6fa980fd6f64203b83307db744010a0ef6c88571f1b03a625be9c96
-- pgo-lint: exact-sha256 48a45724cd53b79b16d33252c086790980e3c1166b3086ef46d3030fe32eb069
-- pgo-lint: exact-sha256 49266495e0cc4d01be46de74d81ad9d1e62a399f62628d159a18801566b92bbd
-- pgo-lint: exact-sha256 493ce41a1d251c01524041320ff6ef8c27eb0476bdec080e17f0d15bb18998b9
-- pgo-lint: exact-sha256 50c249e621c03368bc2e5f1bc8cb6e81ebedd9c6b17936d4c57adafb2b800eb5
-- pgo-lint: exact-sha256 534d7fd61251cbffa0d3a8cc32c6529c8f09856b6bc006cbe80116d4151b6fd8
-- pgo-lint: exact-sha256 55598318114f56b7ba64a1dda0527fe1adbfe37e77c7a79266b735cf2434cf6f
-- pgo-lint: exact-sha256 5820ac033cd6cbc35e22ab288bbe875f7857da1482a9c044deca747b8c744047
-- pgo-lint: exact-sha256 5b7e295c6f3b8d3ec813bf3de26c5be8960fbde6f220d1a43cda228a93ce1eb8
-- pgo-lint: exact-sha256 5be9c0099544b72010d2ab302604491b18169fda87ba4f84661d6f5e647766d8
-- pgo-lint: exact-sha256 5bf22117dda4d26bc2e248f1a5b5231b6950a46ab6d4c77cabe7adb3fc82ba86
-- pgo-lint: exact-sha256 5c266b6a3aca4003a1ce9a93d0197bcc9832b6925b5458724725c41672b93639
-- pgo-lint: exact-sha256 5df90c5b38eee1260d1ba6cbdc51adc767ef46082e9af6cf3ec2d126da9f7efe
-- pgo-lint: exact-sha256 5eaaaf3b26fa88720ad33a249290c6d3ef8a7d9b25c742a6dc64c46f38f01b4d
-- pgo-lint: exact-sha256 5ed804e0468a03cf5e0ade43c371a2ce6c42ef48f8fbbee3618d611422a17ee3
-- pgo-lint: exact-sha256 60f42f94f8d07776352432b678ef034f7403824fb296368b824e6fc8f6c25c8f
-- pgo-lint: exact-sha256 61a9bd723e039be6a32e95eb44d3cad2d06f974f1e327bc14f4df43c1e2deac8
-- pgo-lint: exact-sha256 62554f519182c2be11d4e879345e6ae46e7950d7bb4e40ea48b05c3d563e9d6a
-- pgo-lint: exact-sha256 62a6d1fc3398defb4ca2a72f3e0f443a56e01e53bdfefeb0bf2ff3130385805a
-- pgo-lint: exact-sha256 636942187040059f2820c6f706c77855e61fd6e97517b7d671a60b4cfd9450d5
-- pgo-lint: exact-sha256 66ef8b360f5bd8d8b653eb61c2112804c1ef6637bdbb931cda5bbd4a30690e6d
-- pgo-lint: exact-sha256 68b405e05dc1d933eeec6796ac1c85722a9b2b65e3fe3dbac901e18bab02b5a5
-- pgo-lint: exact-sha256 6e3e0376c4e62eeccd1872f59bce7e897c134f18d3b389d66db3719215e91136
-- pgo-lint: exact-sha256 6f7ef0be34658fa7c8b090da6ca1d1dabf95549983915060d7bb67d0d06c130d
-- pgo-lint: exact-sha256 710ab95a19b58054b2599917871bb94eeea4a9f89c82048c51b84adb8a1a45ab
-- pgo-lint: exact-sha256 712d4fcb1c692bcf1de6944b57904652ebb419f7f93f12514d023cc273799881
-- pgo-lint: exact-sha256 72ad9c71d5bd1f3937b0187b18915101b70469a6685c808a245ad1e6c55c7248
-- pgo-lint: exact-sha256 73b543271faf0be17ea9b995fc2e59d91a2d8b12ae3cab417b6a18f0b743ac50
-- pgo-lint: exact-sha256 78e3c39d2987fdec3f73f542891ace9ea7674f694cf6105b46739fedc38a0d48
-- pgo-lint: exact-sha256 7a7a34866ff0a7086205a91361909de1482a7bca638dd099ffb15005038a1e58
-- pgo-lint: exact-sha256 81017e17bd0f1c0d374b28d119fa5556d91546bc5b438ad41d79e40c22bfa59b
-- pgo-lint: exact-sha256 8264aa1b3e9011c64ba51749a15ddb49936ef439befb6c89541e77c9f6951f89
-- pgo-lint: exact-sha256 835a616015cff2b92fc48fd134e84bd2331b253caea94c2ffab6dfda499824d8
-- pgo-lint: exact-sha256 85d637b66725a26f1a65ab0b63367b844ae881a3859a575d8b3110a1a8d38fc2
-- pgo-lint: exact-sha256 881cad7c9857319c74bbebd54382ce6f15ff5d1007225c02fd031f5dadcf13ba
-- pgo-lint: exact-sha256 8908b29b5a890082da5e689c1c5cd19d50a5e26f66700cae63e57cd608518f34
-- pgo-lint: exact-sha256 8964ae70c6793a9e0fe677f45f826194b20199dc5b7f207a3ce103af80e20412
-- pgo-lint: exact-sha256 8970c1aa8321a3740f93ebab0bc1c47ebf0f008f853cd3907d4697027b63e09e
-- pgo-lint: exact-sha256 89c2ad4cd6a5f3fbe45470d8ff4629add559428d662d9d3ac9249d6ad2df5b57
-- pgo-lint: exact-sha256 8d4d90d23e6d66a51ba434cc68a346cfe89712b5f10e8668b44df5699d070716
-- pgo-lint: exact-sha256 8e41b941a55979096c118e88a396460d7bcd0c90a550546cef1aacdb7d94844a
-- pgo-lint: exact-sha256 8ed86d8dfc777368a4fb4058eeb47d292f29549ad775de290d9fbe6ff085c407
-- pgo-lint: exact-sha256 901a3dd5f59c141cffd2ee41e3ba0a87bbabccee56d359ef70ad8e182996064c
-- pgo-lint: exact-sha256 9737557c132720538ccd3f3356296aed37e29b2390f6e43b28c90ef0021a0e8d
-- pgo-lint: exact-sha256 a00b1651c3aa4e8833b38c433a5eb93d232d61ecbe140befcb570b3b70cb09b5
-- pgo-lint: exact-sha256 a027490a8ca8c2c94516fc7e1b1abbede9499324ffa0cbd2a989afc67ec55345
-- pgo-lint: exact-sha256 a5601de3b0f6973d38980e35e4407013b5f2a7813d9bb03aed005e40ecd76b0c
-- pgo-lint: exact-sha256 a634f00ab222fc2315c25e84d4c716ba2b4dd662df88aef535da1badeda732f9
-- pgo-lint: exact-sha256 a6541b0775c49a48594fe1ce0d9676122beb813c7c2eaeb91d54204daa7d4cfb
-- pgo-lint: exact-sha256 a6da372833da97439262b063f8d179f4c441c4bf14e33cae0c985da51f214f8a
-- pgo-lint: exact-sha256 a7bc2304d4bba7efb053fa69f2b4d058563af7ba722732b121e05462c67e03b9
-- pgo-lint: exact-sha256 ab3dbbf3d199a97625a7187c28c6d1eaf06fbb087ad0669377f10fabc34257aa
-- pgo-lint: exact-sha256 ab46e8a7e6c3463c8a561faa6ac9c165a7d13c9ddd1e13b1dc1eb1c441649f80
-- pgo-lint: exact-sha256 ac883d9de14a148d45f15dda92fcb3f0273f869bda05aed627ce381e4d548219
-- pgo-lint: exact-sha256 b4c1abdc207b6f2e64cc3fde2fc77eb8a4a96e69b8844123883d6be92440a2bf
-- pgo-lint: exact-sha256 b63ac2e2ab0437fcb1a2d473381c13aca6a4bc8f904a4a338d8342cfbdea2f74
-- pgo-lint: exact-sha256 b6ce0ba1af7379625a0639b34d3c4b4415fd00ee80ef3b69acac76980b94079f
-- pgo-lint: exact-sha256 bd77b96b19c1fdb0aab0c71085d34d9015b71a1333dec62a2c5c826645dd265b
-- pgo-lint: exact-sha256 be2d4f967c2206e6c4ea6316e7432f571415d84fa6a54b4da75146dfbb6c8cf9
-- pgo-lint: exact-sha256 befbbf2f20c62e260cc2b1c0d710e2f0e95ce2f18a286be5d0b45becb179c714
-- pgo-lint: exact-sha256 c1849f37998cd3a440932d470fd7152b55d0b1f78ae8391e3f4b2a92c235a8b7
-- pgo-lint: exact-sha256 c5fb225ddbb803116ff01611d9f6fe58c1c5370494222ce5076d21277aae76bf
-- pgo-lint: exact-sha256 d5c74243a766073195d1b3cb8265c0f4265f2d34bf26d419ab64bd2442e446e0
-- pgo-lint: exact-sha256 d81eb7b97c45b87173fd8471cfb458c479c14569c61ea06f13a60b574cc0f4a4
-- pgo-lint: exact-sha256 dcd93e508900f73876471eab2bcdba239e6805065e231b3350656e2b4918cb1c
-- pgo-lint: exact-sha256 e10d8f2e7c38a75bf77555b636d87db1028ed61ee84410805d28309bbe5a0163
-- pgo-lint: exact-sha256 e5b3c717cf3e53cf6a37b657abf504da1942dd3a91f02e5f219612c819a20a03
-- pgo-lint: exact-sha256 e5beaadae8a6041ea26f043fe37563606c09d204ef5cb29e95c1ad84cc2695f1
-- pgo-lint: exact-sha256 ec3e5bbe77f2f0076c3d1dccf237028d98e69a4cf1aa70c38ad3c9ad2d410726
-- pgo-lint: exact-sha256 ecfeb5c4de67238610c6be97d655c5cee1278b3677d86c9f882ec8447a0fdb0f
-- pgo-lint: exact-sha256 f05ac81445b84278971f344a9752a240cbde1a1c0b44ef0dcf634a2611e337f4
-- pgo-lint: exact-sha256 f5117fef2aa63c5c41cff33a06ef44ff41f7a4d01bce95ddb67449a41dbd1222
-- pgo-lint: exact-sha256 f6670498adad2f3b86af9a866c8ec0bb23be62e595ca3852787778a5ef9e6ac1
-- pgo-lint: exact-sha256 f87bd53daf8d160c75b8a32c47fc8c2bceec253f96a9ff94eb735e73b0865689
